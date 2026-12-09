//! `falcon-signer` — hardened pure-Rust offline Falcon-512 signer for GeoCoin L1 sidechains.
//!
//! Security properties:
//! - Private key is NEVER accepted via CLI `argv` (prevents `/proc/<pid>/cmdline` leaks).
//!   Supported modes:
//!   - `falcon-signer --key-stdin <addr|payload|tx>`: stdin line 1 is the 64-hex private key
//!     (32 bytes), stdin line 2 is hex payload or hex tx (omitted for `addr`).
//!   - `falcon-signer --key-fd <fd> <addr|payload|tx>`: reads the 64-hex private key from
//!     inherited descriptor `<fd>` (`3..=1024`) and hex payload/tx from stdin (bounded to 4 MiB).
//! - Disables core dumps (`RLIMIT_CORE=0`, Linux `PR_SET_DUMPABLE=0`).
//! - Zeroizes all private key material, expanded polynomials, and key buffers on drop.
//! - Self-verifies every signature against the derived `GEO...` address (and `tx.sidechain_owner`).

use std::env;
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use zeroize::{Zeroize, Zeroizing};

use geocoin_falcon_signer::tx::TxError;
use geocoin_falcon_signer::{
    SignerError, decode_seed32_hex, derive_address_from_seed, sign_payload_bytes,
    sign_sidechain_tx_bytes,
};

const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 256;

fn harden_process() {
    #[cfg(unix)]
    {
        use rustix::process::{Resource, Rlimit, setrlimit};
        let _ = setrlimit(
            Resource::Core,
            Rlimit {
                current: Some(0),
                maximum: Some(0),
            },
        );
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{DumpableBehavior, set_dumpable_behavior};
        let _ = set_dumpable_behavior(DumpableBehavior::NotDumpable);
    }
}

fn print_usage() {
    let _ = writeln!(
        io::stderr(),
        "usage:\n  \
         falcon-signer --key-stdin <payload|tx|addr>\n    \
           stdin line 1: 64-hex private key (32 bytes)\n    \
           stdin line 2: payload_hex or tx_hex (omitted for addr)\n  \
         falcon-signer --key-fd <fd> <payload|tx|addr>\n    \
           fd <fd>: 64-hex private key (32 bytes)\n    \
           stdin:   payload_hex or tx_hex (omitted for addr)"
    );
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    let mut buf = Zeroizing::new([0u8; 4096]);
    loop {
        match reader.read(buf.as_mut()) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.len() + n > max_bytes {
                    out.zeroize();
                    return Err("input exceeded size limit");
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                out.zeroize();
                return Err("read failed");
            }
        }
    }
}

fn read_key_and_payload_stdin(
    need_payload: bool,
) -> Result<(Zeroizing<String>, String), &'static str> {
    let mut stdin = io::stdin().lock();
    let mut key_bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY_BYTES));
    let mut payload_bytes = Vec::new();
    let mut reading_key = true;
    let mut buf = Zeroizing::new([0u8; 4096]);

    loop {
        match stdin.read(buf.as_mut()) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if reading_key {
                        if b == b'\n' {
                            reading_key = false;
                            if !need_payload {
                                // Stop immediately after key line in `addr` mode.
                                let key_str = String::from_utf8(std::mem::take(&mut *key_bytes))
                                    .map_err(|err| {
                                        let mut bytes = err.into_bytes();
                                        bytes.zeroize();
                                        "non-UTF8 key"
                                    })?;
                                return Ok((Zeroizing::new(key_str), String::new()));
                            }
                        } else {
                            if key_bytes.len() >= MAX_KEY_BYTES {
                                return Err("key line exceeded size limit");
                            }
                            key_bytes.push(b);
                        }
                    } else {
                        if payload_bytes.len() >= MAX_INPUT_BYTES {
                            return Err("payload exceeded size limit");
                        }
                        payload_bytes.push(b);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("stdin read failed"),
        }
    }

    let key_str = String::from_utf8(std::mem::take(&mut *key_bytes)).map_err(|err| {
        let mut bytes = err.into_bytes();
        bytes.zeroize();
        "non-UTF8 key"
    })?;
    let payload_str = String::from_utf8(payload_bytes).map_err(|_| "non-UTF8 payload")?;
    Ok((Zeroizing::new(key_str), payload_str))
}

fn read_key_from_fd(fd: u32) -> Result<Zeroizing<String>, &'static str> {
    #[cfg(target_os = "linux")]
    let path = format!("/proc/self/fd/{fd}");
    #[cfg(all(unix, not(target_os = "linux")))]
    let path = format!("/dev/fd/{fd}");
    #[cfg(not(unix))]
    {
        let _ = fd;
        return Err("--key-fd is only supported on Unix platforms");
    }

    #[cfg(unix)]
    {
        let file = File::open(path).map_err(|_| "failed to open key fd")?;
        let mut raw = Zeroizing::new(read_bounded(file, MAX_KEY_BYTES)?);
        let key_str = String::from_utf8(std::mem::take(&mut *raw)).map_err(|err| {
            let mut bytes = err.into_bytes();
            bytes.zeroize();
            "non-UTF8 key"
        })?;
        Ok(Zeroizing::new(key_str))
    }
}

fn write_line_checked(s: &str) -> Result<(), ExitCode> {
    let mut stdout = io::stdout().lock();
    if stdout.write_all(s.as_bytes()).is_err()
        || stdout.write_all(b"\n").is_err()
        || stdout.flush().is_err()
    {
        let _ = writeln!(io::stderr(), "stdout write failed");
        return Err(ExitCode::from(5));
    }
    Ok(())
}

fn validate_mode(mode: &str) -> Result<&str, ExitCode> {
    match mode {
        "addr" | "payload" | "tx" => Ok(mode),
        other => {
            let _ = writeln!(io::stderr(), "unknown mode: {other}");
            Err(ExitCode::from(2))
        }
    }
}

fn run() -> Result<(), ExitCode> {
    harden_process();
    let args: Vec<String> = env::args().collect();

    let (mode, key_hex, data_hex): (&str, Zeroizing<String>, String) =
        if args.len() == 3 && args[1] == "--key-stdin" {
            let mode = validate_mode(args[2].as_str())?;
            let need_payload = mode != "addr";
            let (k, d) = read_key_and_payload_stdin(need_payload).map_err(|e| {
                let _ = writeln!(io::stderr(), "{e}");
                ExitCode::from(2)
            })?;
            (mode, k, d)
        } else if args.len() == 4 && args[1] == "--key-fd" {
            let fd_val: u32 = args[2].parse().map_err(|_| {
                let _ = writeln!(io::stderr(), "invalid --key-fd value (must be 3..=1024)");
                ExitCode::from(2)
            })?;
            if !(3..=1024).contains(&fd_val) {
                let _ = writeln!(io::stderr(), "invalid --key-fd value (must be 3..=1024)");
                return Err(ExitCode::from(2));
            }
            let mode = validate_mode(args[3].as_str())?;
            let k = read_key_from_fd(fd_val).map_err(|e| {
                let _ = writeln!(io::stderr(), "{e}");
                ExitCode::from(2)
            })?;
            let d = if mode != "addr" {
                let raw = read_bounded(io::stdin().lock(), MAX_INPUT_BYTES).map_err(|e| {
                    let _ = writeln!(io::stderr(), "{e}");
                    ExitCode::from(2)
                })?;
                String::from_utf8(raw).map_err(|_| {
                    let _ = writeln!(io::stderr(), "stdin payload is not valid UTF-8");
                    ExitCode::from(2)
                })?
            } else {
                String::new()
            };
            (mode, k, d)
        } else {
            print_usage();
            return Err(ExitCode::from(2));
        };

    let seed = decode_seed32_hex(&key_hex).map_err(|e| {
        let _ = writeln!(io::stderr(), "{e}");
        ExitCode::from(2)
    })?;

    match mode {
        "addr" => {
            let addr = derive_address_from_seed(&seed).map_err(|e| {
                let _ = writeln!(io::stderr(), "{e}");
                ExitCode::from(3)
            })?;
            write_line_checked(&addr)
        }
        "payload" => {
            let trimmed = data_hex.trim();
            if trimmed.is_empty() {
                let _ = writeln!(io::stderr(), "payload_hex invalid or empty");
                return Err(ExitCode::from(2));
            }
            let payload = hex::decode(trimmed).map_err(|_| {
                let _ = writeln!(io::stderr(), "payload_hex invalid or empty");
                ExitCode::from(2)
            })?;
            if payload.is_empty() {
                let _ = writeln!(io::stderr(), "payload_hex invalid or empty");
                return Err(ExitCode::from(2));
            }
            let sig = sign_payload_bytes(&seed, &payload).map_err(|e| {
                let _ = writeln!(io::stderr(), "{e}");
                ExitCode::from(3)
            })?;
            write_line_checked(&hex::encode(sig))
        }
        "tx" => {
            let trimmed = data_hex.trim();
            if trimmed.is_empty() {
                let _ = writeln!(io::stderr(), "tx_hex invalid or empty");
                return Err(ExitCode::from(2));
            }
            let tx_bytes = hex::decode(trimmed).map_err(|_| {
                let _ = writeln!(io::stderr(), "tx_hex invalid or empty");
                ExitCode::from(2)
            })?;
            if tx_bytes.is_empty() {
                let _ = writeln!(io::stderr(), "tx_hex invalid or empty");
                return Err(ExitCode::from(2));
            }
            let signed = sign_sidechain_tx_bytes(&seed, &tx_bytes).map_err(|e| {
                let _ = writeln!(io::stderr(), "{e}");
                match e {
                    SignerError::Tx(
                        TxError::MissingSidechainOwner
                        | TxError::OwnerMismatch
                        | TxError::SelfVerifyFailed,
                    ) => ExitCode::from(4),
                    _ => ExitCode::from(3),
                }
            })?;
            write_line_checked(&hex::encode(signed))
        }
        _ => unreachable!("mode validated upfront"),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => code,
    }
}
