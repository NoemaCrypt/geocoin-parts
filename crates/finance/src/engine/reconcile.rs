//! Asynchronous reconciliation engine connecting `BatchSource` to ACID contract transitions.
//!
//! - Polls unique `batch_id`s OUTSIDE the SQLite lock with bounded concurrency (`MAX_POLL_CONCURRENCY`).
//! - Evaluates installment `term_due` transitions even when the backend is temporarily unreachable.
//! - Exposes [`FinanceEngine::reconcile_one_strict`] so `close_bonus` fails closed on source errors.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use geocoin_parts_core::{CountryCode, FinanceBatchState, Money, share_pct, split_by_percents};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::ledger::{current_root_tx, post_entry_tx};
use super::{
    FinanceEngine, FinanceError, is_terminal, list_contracts_tx, load_contract_tx,
    release_escrow_tx, update_contract_tx,
};
use crate::model::{
    Contract, ContractKind, ContractStatus, ENTRY_BONUS_ACCRUAL, LedgerEntry, Note, TrancheStatus,
};

const MAX_POLL_CONCURRENCY: usize = 6;

impl FinanceEngine {
    /// Best-effort single-contract reconciliation: if the source is unreachable, still evaluates
    /// time-based installment `term_due` transitions and returns `Ok(())`.
    pub async fn reconcile_one(self: &Arc<Self>, id: &str) -> Result<(), FinanceError> {
        self.reconcile_one_inner(id, false).await
    }

    /// Strict single-contract reconciliation used before irreversible actions like `close_bonus`:
    /// returns `Err(FinanceError::SourceUnavailable)` if the upstream batch source fails.
    pub async fn reconcile_one_strict(self: &Arc<Self>, id: &str) -> Result<(), FinanceError> {
        self.reconcile_one_inner(id, true).await
    }

    async fn reconcile_one_inner(
        self: &Arc<Self>,
        id: &str,
        strict: bool,
    ) -> Result<(), FinanceError> {
        let eng_read = Arc::clone(self);
        let id_read = id.to_string();
        let meta_opt = tokio::task::spawn_blocking(
            move || -> Result<Option<(String, ContractKind)>, FinanceError> {
                let conn = eng_read.lock_conn()?;
                let c = load_contract_tx(&conn, &id_read)?
                    .ok_or_else(|| FinanceError::NotFound(id_read))?;
                if is_terminal(c.status) {
                    return Ok(None);
                }
                Ok(Some((c.batch_id, c.kind)))
            },
        )
        .await
        .map_err(|e| FinanceError::Internal(anyhow::anyhow!("reconcile read panicked: {e}")))??;

        let Some((batch_id, kind)) = meta_opt else {
            return Ok(());
        };

        let st_opt = match self.source.batch_state(&batch_id).await {
            Ok(s) => Some(s),
            Err(e) => {
                if strict {
                    return Err(FinanceError::SourceUnavailable(format!(
                        "batch {batch_id} source unavailable: {e}"
                    )));
                }
                tracing::debug!("reconcile {id}: source fetch failed: {e}");
                if kind != ContractKind::Installment {
                    return Ok(());
                }
                None
            }
        };

        let eng_apply = Arc::clone(self);
        let id_apply = id.to_string();
        tokio::task::spawn_blocking(move || eng_apply.apply_reconcile(&id_apply, st_opt.as_ref()))
            .await
            .map_err(|e| FinanceError::Internal(anyhow::anyhow!("reconcile apply panicked: {e}")))?
    }

    /// Reconciles all non-terminal contracts, deduplicating network fetches per `batch_id`
    /// with bounded concurrency and running all SQLite/FS work on `spawn_blocking` threads.
    pub async fn reconcile_all(self: &Arc<Self>) -> Result<()> {
        self.reconcile_all_inner(None).await
    }

    /// Same as [`Self::reconcile_all`], but cancels pending HTTP fetches promptly when `shutdown`
    /// signals `true` without interrupting any in-progress SQLite transaction.
    pub async fn reconcile_all_cancellable(
        self: &Arc<Self>,
        shutdown: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        self.reconcile_all_inner(Some(shutdown)).await
    }

    async fn reconcile_all_inner(
        self: &Arc<Self>,
        mut shutdown: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        let eng_list = Arc::clone(self);
        let active: Vec<(String, String, ContractKind)> =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let conn = eng_list.lock_conn()?;
                Ok(list_contracts_tx(&conn)?
                    .into_iter()
                    .filter(|c| !is_terminal(c.status))
                    .map(|c| (c.id, c.batch_id, c.kind))
                    .collect())
            })
            .await
            .context("reconcile list panicked")??;

        if active.is_empty() {
            return Ok(());
        }

        let unique_batches: Vec<String> = active
            .iter()
            .map(|(_, b, _)| b.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let sem = Arc::new(Semaphore::new(MAX_POLL_CONCURRENCY));
        let mut join_set = JoinSet::new();
        for bid in unique_batches {
            let src = Arc::clone(&self.source);
            let sem_c = Arc::clone(&sem);
            join_set.spawn(async move {
                let Ok(_permit) = sem_c.acquire_owned().await else {
                    return (bid, Err(anyhow::anyhow!("poll semaphore closed")));
                };
                let res = src.batch_state(&bid).await;
                (bid, res)
            });
        }

        let mut states: HashMap<String, FinanceBatchState> = HashMap::new();
        loop {
            let next = if let Some(ref mut rx) = shutdown {
                if *rx.borrow() {
                    join_set.abort_all();
                    return Ok(());
                }
                tokio::select! {
                    biased;
                    _ = rx.changed() => {
                        join_set.abort_all();
                        return Ok(());
                    }
                    joined = join_set.join_next() => joined,
                }
            } else {
                join_set.join_next().await
            };
            let Some(res) = next else {
                break;
            };
            match res {
                Ok((bid, Ok(st))) => {
                    states.insert(bid, st);
                }
                Ok((bid, Err(e))) => {
                    tracing::warn!("reconcile fetch failed for batch {bid}: {e}");
                }
                Err(e) if e.is_cancelled() => {}
                Err(e) => tracing::warn!("reconcile poll task failed: {e}"),
            }
        }

        let has_installments = active
            .iter()
            .any(|(_, _, kind)| *kind == ContractKind::Installment);
        if states.is_empty() && !has_installments {
            return Ok(());
        }

        let eng_apply = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            for (cid, bid, kind) in active {
                let st_opt = states.get(&bid);
                if st_opt.is_none() && kind != ContractKind::Installment {
                    continue;
                }
                if let Err(e) = eng_apply.apply_reconcile(&cid, st_opt) {
                    tracing::warn!("reconcile {cid} failed: {e}");
                }
            }
        })
        .await
        .context("reconcile apply panicked")?;
        Ok(())
    }

    pub(super) fn apply_reconcile(
        &self,
        id: &str,
        st_opt: Option<&FinanceBatchState>,
    ) -> Result<(), FinanceError> {
        let auto_report: Option<(Contract, LedgerEntry, String)> = {
            let mut conn = self.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let Some(mut c) = load_contract_tx(&tx, id)? else {
                return Ok(());
            };
            if is_terminal(c.status) {
                return Ok(());
            }
            let before_json =
                serde_json::to_string(&c).map_err(|e| FinanceError::Internal(e.into()))?;

            if let Some(st) = st_opt {
                if !st.label.is_empty() && c.label.is_empty() {
                    c.label = st.label.clone();
                }
                c.units_total = st.units_total.max(c.units_total);
                if c.kind != ContractKind::Installment {
                    c.units_redeemed = st.units_redeemed.max(c.units_redeemed);
                }
                if let Some(ref cust) = st.custody {
                    if cust.since_ts >= c.custody_since {
                        c.custody_holder = cust.holder.clone();
                        c.custody_country = cust.country.clone();
                        c.custody_since = cust.since_ts;
                    }
                }
            }

            let mut emitted_report = None;
            let mut bonus_wrote_rows = false;
            match c.kind {
                ContractKind::Escrow => {
                    if let Some(st) = st_opt {
                        // STRICT STATE MACHINE: ONLY `Locked` escrows can be accepted & released!
                        // Also verifies `zone.country` when configured.
                        if c.status == ContractStatus::Locked
                            && !c.zone.dealer_id.is_empty()
                            && st.holder() == c.zone.dealer_id
                            && (c.zone.country.is_empty()
                                || st.country().eq_ignore_ascii_case(&c.zone.country))
                        {
                            c.status = ContractStatus::Accepted;
                            c.accepted_at = Utc::now().timestamp();
                            if c.auto_release {
                                let entry = release_escrow_tx(
                                    &tx,
                                    &mut c,
                                    Note {
                                        text: "авто-выплата: приёмка подтверждена custody-чекпоинтом учётного контура".into(),
                                        key: "note.releaseAuto".into(),
                                        args: vec![],
                                    },
                                )?;
                                let root = current_root_tx(&tx)?;
                                emitted_report = Some((c.clone(), entry, root));
                            }
                        }
                    }
                }
                ContractKind::Installment => {
                    // Evaluates BOTH sell-through thresholds (when batch state is available)
                    // AND contract `term_due` transitions (even offline!).
                    reconcile_installment_in_place(&mut c, st_opt)?;
                }
                ContractKind::Bonus => {
                    if let Some(st) = st_opt {
                        bonus_wrote_rows = reconcile_bonus_tx(&tx, &mut c, st)?;
                    }
                }
            }

            let after_json =
                serde_json::to_string(&c).map_err(|e| FinanceError::Internal(e.into()))?;
            if after_json != before_json || bonus_wrote_rows || emitted_report.is_some() {
                update_contract_tx(&tx, &c)?;
                tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
            }
            emitted_report
        };

        if let Some((contract, entry, root)) = auto_report {
            if let Err(e) = self.write_report(&contract, &[entry], "escrow-release", &root) {
                tracing::error!("escrow {} auto-release report error: {e}", contract.id);
            }
        }
        Ok(())
    }
}

fn reconcile_installment_in_place(
    c: &mut Contract,
    st_opt: Option<&FinanceBatchState>,
) -> Result<(), FinanceError> {
    if c.status != ContractStatus::Active {
        return Ok(());
    }
    if let Some(st) = st_opt {
        // Count only non-grey redemptions matching the contract's authorized country (if specified).
        // Always filter out custody_mismatch/custody_critical flags when per-unit redemptions are
        // present, and NEVER fall back to unverified units_redeemed when a country filter is set.
        let eligible_redeemed = if !st.redemptions.is_empty() {
            let unique_ids: HashSet<&str> = st
                .redemptions
                .iter()
                .filter(|r| {
                    let uid = r.unit_id.trim();
                    if uid.is_empty() {
                        return false;
                    }
                    let country_ok = c.zone.country.is_empty()
                        || r.country.trim().eq_ignore_ascii_case(&c.zone.country);
                    let grey = r
                        .risk_flags
                        .iter()
                        .any(|f| f == "custody_mismatch" || f == "custody_critical");
                    country_ok && !grey
                })
                .map(|r| r.unit_id.trim())
                .collect();
            unique_ids.len()
        } else if c.zone.country.is_empty() {
            st.units_redeemed
        } else {
            0
        };
        c.units_redeemed = c.units_redeemed.max(eligible_redeemed);
    }

    let pcts: Vec<u8> = c.tranches.iter().map(|t| t.pay_pct).collect();
    let amounts = split_by_percents(c.sum, &pcts).map_err(|e| FinanceError::Internal(e.into()))?;
    let share = share_pct(c.units_redeemed, c.units_total);
    let now = Utc::now().timestamp();
    let due = c.due_date_ts();
    let term_due = due > 0 && now >= due;

    for (i, tr) in c.tranches.iter_mut().enumerate() {
        if tr.status != TrancheStatus::Pending {
            continue;
        }
        if tr.redeem_pct > 0 && share >= tr.redeem_pct {
            tr.status = TrancheStatus::Payable;
            tr.amount = amounts[i];
            tr.note = format!("порог {}% выбытия достигнут (факт {share}%)", tr.redeem_pct);
            tr.note_key = "tranche.threshold".into();
            tr.note_args = vec![tr.redeem_pct.to_string(), share.to_string()];
        } else if tr.redeem_pct == 0 && term_due {
            tr.status = TrancheStatus::Payable;
            tr.amount = amounts[i];
            tr.note = "по сроку договора".into();
            tr.note_key = "tranche.term".into();
            tr.note_args = vec![];
        } else if term_due {
            tr.status = TrancheStatus::Payable;
            tr.amount = amounts[i];
            tr.note = "наступил срок договора — плановая выплата".into();
            tr.note_key = "tranche.due".into();
            tr.note_args = vec![];
        }
    }
    Ok(())
}

fn reconcile_bonus_tx(
    tx: &Transaction<'_>,
    c: &mut Contract,
    st: &FinanceBatchState,
) -> Result<bool, FinanceError> {
    if c.status != ContractStatus::Active || c.units_total == 0 {
        return Ok(false);
    }
    let units_total_i128 = i128::try_from(c.units_total)
        .map_err(|_| FinanceError::Internal(anyhow::anyhow!("units_total overflow")))?;
    let pool_i128 = i128::from(c.pool.minor());
    if pool_i128 <= 0 {
        return Ok(false);
    }

    let allowed: HashSet<&str> = c
        .allowed_countries
        .iter()
        .map(CountryCode::as_str)
        .collect();

    let mut eligible_count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM processed_redemptions WHERE contract_id = ?1 AND eligible = 1",
            params![&c.id],
            |r| r.get(0),
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;

    let mut wrote_any = false;
    for r in &st.redemptions {
        let uid = r.unit_id.trim();
        if uid.is_empty() {
            continue;
        }
        // Deduplicate strictly by (contract_id, unit_id) in SQLite — immune to ordering shifts!
        let seen: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM processed_redemptions WHERE contract_id = ?1 AND unit_id = ?2",
                params![&c.id, uid],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::Internal(e.into()))?;
        if seen.is_some() {
            continue;
        }

        let has_grey_flag = r
            .risk_flags
            .iter()
            .any(|f| f == "custody_mismatch" || f == "custody_critical");
        let country_upper = r.country.trim().to_ascii_uppercase();
        let country_ok = allowed.contains(country_upper.as_str()) && !has_grey_flag;

        if country_ok {
            // Exact cumulative floor (Bresenham) allocation so 100% compliant sell-through
            // distributes the entire pool down to the last cent with zero stranded remainders.
            let prev_k = i128::from(eligible_count);
            let next_k = prev_k + 1;
            let cum_prev = (pool_i128 * prev_k) / units_total_i128;
            let cum_next = (pool_i128 * next_k) / units_total_i128;
            let already = c
                .accrued_money
                .checked_add(c.paid_money)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let remaining = (c.pool.minor() - already.minor()).max(0);
            let delta = (cum_next - cum_prev).max(0).min(i128::from(remaining)) as i64;
            if delta > 0 {
                let delta_m = Money(delta);
                post_entry_tx(
                    tx,
                    &c.account_accrued(),
                    &c.account_pool(),
                    delta_m,
                    &c.currency,
                    ENTRY_BONUS_ACCRUAL,
                    &format!("{}/{uid}", c.id),
                    Note {
                        text: format!(
                            "погашение в разрешённой зоне ({}), custody: {}",
                            country_upper, r.holder
                        ),
                        key: "note.bonusAccrual".into(),
                        args: vec![country_upper, r.holder.clone()],
                    },
                )?;
                c.accrued_money = c
                    .accrued_money
                    .checked_add(delta_m)
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            }
            eligible_count += 1;
        } else {
            let prev_b = i128::try_from(c.blocked_units).unwrap_or(0);
            let next_b = prev_b + 1;
            let raw_b_delta = (((pool_i128 * next_b) / units_total_i128)
                - ((pool_i128 * prev_b) / units_total_i128))
                .max(0);
            let rem_block = (c.pool.minor() - c.blocked_money.minor()).max(0);
            let b_delta = raw_b_delta.min(i128::from(rem_block)) as i64;
            c.blocked_units = c.blocked_units.saturating_add(1);
            if b_delta > 0 {
                c.blocked_money = c
                    .blocked_money
                    .checked_add(Money(b_delta))
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            }
        }

        tx.execute(
            "INSERT INTO processed_redemptions (contract_id, unit_id, eligible) VALUES (?1, ?2, ?3)",
            params![&c.id, uid, if country_ok { 1i64 } else { 0i64 }],
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
        wrote_any = true;
    }
    Ok(wrote_any)
}
