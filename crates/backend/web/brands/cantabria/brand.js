/*
 * Cantabria Labs — brand behaviour for the GeoCoin Parts authenticity checker.
 *
 * Runs after the checker's inline script (the backend injects it with `defer`):
 * replaces the GeoCoin wordmark with the corporate one, re-words the page in
 * the five checker locales and defaults a first visit to Cantabria Labs'
 * own coordinates — light theme, Spanish copy.
 */
(() => {
  const themeKey = 'geocoin-theme';

  /* ── lights on by default (corporate look), keep a returned dark mode ── */
  let storedTheme = null;
  try { storedTheme = localStorage.getItem(themeKey); } catch {}
  if (!storedTheme) {
    document.documentElement.dataset.theme = 'light';
    try { localStorage.setItem(themeKey, 'light'); } catch {}
  }

  /* ── wordmark: the corporate logo file, replaces the GeoCoin mark ── */
  const brand = document.querySelector('.brand');
  if (brand) {
    brand.innerHTML =
      '<img class="brand__logo" src="/brand/logo.svg" alt="Cantabria Labs">';
    brand.setAttribute('aria-label', 'Cantabria Labs');
  }

  const icon = document.querySelector('link[rel="icon"]');
  if (icon) icon.href = '/brand/favicon.svg';

  /* ── copy: same keys as the checker's I18N dictionary ── */
  const COPY = {
    es: {
      title: 'Cantabria Labs — Verificación de autenticidad',
      tagline: 'Investigación dermatológica · salud de la piel',
      h1: 'Verifique su producto',
      lead: 'Escanee el código QR del envase o introduzca el identificador de la unidad. La consulta es gratuita, no abre la capa de rascado y el estado del producto queda anclado en la blockchain de GeoCoin.',
      netChip: 'nodo de verificación',
      batchItem: 'Producto:',
      batchIssued: 'Fabricado en:',
      batchRecipient: 'Distribuido a:',
      redeemTitle: 'Activación del código de compra',
      redeemNote: 'No abra el envase antes de la compra. La activación es irreversible y queda registrada en la blockchain: el código no puede reutilizarse y las etiquetas clonadas se detectan al instante.',
      footer: 'Cantabria Labs · verificación de autenticidad · registro anclado en la blockchain de GeoCoin',
      vOkDefault: 'Producto original. Fabricado por Cantabria Labs y todavía sin activar.',
      vOkRedeemed: 'Producto activado por su primer propietario. Ciclo de vida cerrado.',
      vNotFound: 'Unidad no encontrada en el registro de Cantabria Labs. Posible falsificación.',
    },
    en: {
      title: 'Cantabria Labs — authenticity check',
      tagline: 'Dermatological research · skin health',
      h1: 'Verify your product',
      lead: 'Scan the QR code on the packaging or enter the unit identifier. Checking is free, never opens the scratch layer, and the product status is anchored to the GeoCoin blockchain.',
      netChip: 'verification node',
      batchItem: 'Product:',
      batchIssued: 'Manufactured at:',
      batchRecipient: 'Distributed to:',
      redeemTitle: 'Purchase code activation',
      redeemNote: 'Do not open the packaging before purchase. Activation is irreversible and recorded on the blockchain: the code cannot be reused and cloned labels are detected at once.',
      footer: 'Cantabria Labs · authenticity check · registry anchored to the GeoCoin blockchain',
      vOkDefault: 'Original product. Manufactured by Cantabria Labs, not yet activated.',
      vOkRedeemed: 'Product activated by its first owner. Lifecycle closed.',
      vNotFound: 'Unit not found in the Cantabria Labs registry. Possible counterfeit.',
    },
    ru: {
      title: 'Cantabria Labs — проверка подлинности',
      tagline: 'Дерматологические исследования · здоровье кожи',
      h1: 'Проверьте продукт',
      lead: 'Отсканируйте QR-код на упаковке или введите идентификатор единицы. Проверка бесплатна, не вскрывает скретч-слой, а статус продукта закреплён в блокчейне GeoCoin.',
      netChip: 'узел проверки',
      batchItem: 'Продукт:',
      batchIssued: 'Изготовлено:',
      batchRecipient: 'Передано:',
      redeemTitle: 'Активация кода покупки',
      redeemNote: 'Не вскрывайте упаковку до покупки. Активация необратима и фиксируется в блокчейне: код нельзя использовать повторно, а клонированные этикетки выявляются сразу.',
      footer: 'Cantabria Labs · проверка подлинности · реестр закреплён в блокчейне GeoCoin',
      vOkDefault: 'Оригинал. Выпущено Cantabria Labs, ещё не активировано.',
      vOkRedeemed: 'Продукт активирован первым владельцем. Жизненный цикл закрыт.',
      vNotFound: 'Единица не найдена в реестре Cantabria Labs. Возможна подделка.',
    },
    de: {
      title: 'Cantabria Labs — Echtheitsprüfung',
      tagline: 'Dermatologische Forschung · Hautgesundheit',
      h1: 'Produkt prüfen',
      lead: 'Scannen Sie den QR-Code auf der Verpackung oder geben Sie die Unit-Kennung ein. Die Prüfung ist kostenlos, öffnet die Rubbelschicht nicht, und der Produktstatus ist in der GeoCoin-Blockchain verankert.',
      netChip: 'Prüfknoten',
      batchItem: 'Produkt:',
      batchIssued: 'Hergestellt in:',
      batchRecipient: 'Geliefert an:',
      redeemTitle: 'Kaufcode aktivieren',
      redeemNote: 'Öffnen Sie die Verpackung nicht vor dem Kauf. Die Aktivierung ist unwiderruflich und wird in der Blockchain festgehalten: der Code ist nicht wiederverwendbar, geklonte Etiketten werden sofort erkannt.',
      footer: 'Cantabria Labs · Echtheitsprüfung · Register in der GeoCoin-Blockchain verankert',
      vOkDefault: 'Originalprodukt. Von Cantabria Labs hergestellt, noch nicht aktiviert.',
      vOkRedeemed: 'Produkt vom ersten Eigentümer aktiviert. Lebenszyklus abgeschlossen.',
      vNotFound: 'Einheit im Cantabria-Labs-Register nicht gefunden. Mögliche Fälschung.',
    },
    zh: {
      title: 'Cantabria Labs — 正品验证',
      tagline: '皮肤医学研究 · 皮肤健康',
      h1: '验证您的产品',
      lead: '扫描包装上的二维码或输入单元编号。查询免费，不刮开涂层，产品状态锚定于 GeoCoin 区块链。',
      netChip: '验证节点',
      batchItem: '产品：',
      batchIssued: '生产于：',
      batchRecipient: '发往：',
      redeemTitle: '购买码激活',
      redeemNote: '购买前请勿打开包装。激活不可撤销并记录在区块链上：代码不可重复使用，克隆标签会被立即识别。',
      footer: 'Cantabria Labs · 正品验证 · 登记锚定于 GeoCoin 区块链',
      vOkDefault: '正品。由 Cantabria Labs 生产，尚未激活。',
      vOkRedeemed: '已由首位所有者激活，生命周期已结束。',
      vNotFound: '在 Cantabria Labs 登记中未找到该单元，可能为伪造品。',
    },
  };

  const BATCH_TITLE = {
    es: 'Cantabria Labs — lote',
    en: 'Cantabria Labs — batch',
    ru: 'Cantabria Labs — партия',
    de: 'Cantabria Labs — Charge',
    zh: 'Cantabria Labs — 批次',
  };

  for (const lang of Object.keys(COPY)) {
    try { Object.assign(I18N[lang], COPY[lang]); } catch {}
  }

  /* ── footer: product lines + brand claim (static, not localized) ── */
  const footer = document.querySelector('.site-footer');
  if (footer) {
    const lines = document.createElement('p');
    lines.className = 'brand-lines';
    lines.textContent = 'HELIOCARE · ENDOCARE · NEORETIN · BIRETIX · CUMLAUDE · IRALTONE';
    const claim = document.createElement('p');
    claim.className = 'brand-claim';
    claim.textContent = 'celebrate life';
    footer.append(lines, claim);
  }

  /* ── batch page heading keeps the brand, not the GeoCoin product name ── */
  const setBrandBatchTitle = () => {
    const h1 = document.querySelector('.hero h1');
    if (h1) h1.textContent = BATCH_TITLE[cur] || BATCH_TITLE.en;
  };
  if (typeof batchPage === 'function') {
    const original = batchPage;
    batchPage = function brandedBatchPage(id) {
      const out = original(id);
      setBrandBatchTitle();
      return out;
    };
  }
  if (typeof renderBatch === 'function') {
    const origRenderBatch = renderBatch;
    renderBatch = function brandedRenderBatch(d) {
      setBrandBatchTitle();
      return origRenderBatch(d);
    };
  }

  /* ── first visit lands in Spanish; a language the visitor picked wins ── */
  const choiceKey = 'cantabria-locale';
  document.addEventListener('click', (e) => {
    const btn = e.target && e.target.closest && e.target.closest('[data-locale]');
    if (btn) { try { localStorage.setItem(choiceKey, btn.dataset.locale); } catch {} }
  }, true);

  let chosen = null;
  try { chosen = localStorage.getItem(choiceKey); } catch {}
  applyLocale(chosen && Object.prototype.hasOwnProperty.call(LOCALES, chosen) ? chosen : 'es');
})();
