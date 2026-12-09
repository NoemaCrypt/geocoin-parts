//! Canonical Merkle tree for GeoCoin Parts.
//!
//! Cryptographic specification:
//! - Leaf: `SHA-256("geocoin:parts:leaf:v1" || unit_id_32B || claim_hash_32B)`
//! - Internal node: `SHA-256("geocoin:parts:node:v1" || min(a, b) || max(a, b))`
//!   where `min`/`max` use full 32-byte unsigned big-endian lexicographical ordering.
//! - Odd trailing node: promoted unchanged to the next level (no leaf duplication).
//! - Single-leaf batch: `root = leaf(unit_id, claim_hash)` with empty proof.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};
use thiserror::Error;

pub const LEAF_DOMAIN: &[u8] = b"geocoin:parts:leaf:v1";
pub const NODE_DOMAIN: &[u8] = b"geocoin:parts:node:v1";

/// Maximum proof depth accepted by [`verify_unit_proof`] and [`verify_proof`].
/// A depth of 64 supports up to 2^64 leaves.
pub const MAX_PROOF_DEPTH: usize = 64;

pub type Digest32 = [u8; 32];

#[derive(Debug, Error)]
pub enum MerkleError {
    #[error("empty leaf set")]
    EmptyTree,
    #[error("duplicate leaf hash at index {0}")]
    DuplicateLeaf(usize),
    #[error("invalid leaf file length {0}: must be non-empty multiple of 32 bytes")]
    InvalidLeafFileLength(u64),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// Computes `SHA-256(LEAF_DOMAIN || unit_id || claim_hash)`.
#[must_use]
pub fn leaf(unit_id: &Digest32, claim_hash: &Digest32) -> Digest32 {
    let mut h = Sha256::new();
    h.update(LEAF_DOMAIN);
    h.update(unit_id);
    h.update(claim_hash);
    h.finalize().into()
}

/// Computes `SHA-256(NODE_DOMAIN || min(a, b) || max(a, b))` using full 32-byte
/// unsigned lexicographical comparison (commutative even on 8-byte prefix ties).
#[must_use]
pub fn parent(a: &Digest32, b: &Digest32) -> Digest32 {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut h = Sha256::new();
    h.update(NODE_DOMAIN);
    h.update(lo);
    h.update(hi);
    h.finalize().into()
}

/// Computes the Merkle root from a binary file of packed 32-byte leaf hashes
/// using O(1) RAM via temporary level files inside a unique temp dir under `work_dir`.
///
/// Unlike [`Tree::new`], this streaming algorithm operates in O(1) RAM and therefore
/// does not check for duplicate leaf hashes; callers are responsible for leaf uniqueness
/// (e.g., CSPRNG 128-bit/256-bit `unit_id`s).
pub fn streaming_root(leaves_path: &Path, work_dir: &Path) -> Result<Digest32, MerkleError> {
    let mut initial_file = File::open(leaves_path)?;
    let meta_len = initial_file.metadata()?.len();
    if meta_len == 0 || meta_len % 32 != 0 {
        return Err(MerkleError::InvalidLeafFileLength(meta_len));
    }

    let count_initial = meta_len / 32;
    if count_initial == 1 {
        let mut buf = [0u8; 33];
        let mut filled = 0usize;
        while filled < buf.len() {
            match initial_file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        if filled != 32 {
            return Err(MerkleError::InvalidLeafFileLength(filled as u64));
        }
        let mut root = [0u8; 32];
        root.copy_from_slice(&buf[..32]);
        return Ok(root);
    }

    let tmp_dir = tempfile::Builder::new()
        .prefix("merkle-")
        .tempdir_in(work_dir)?;

    // First reduction reads from the already-opened handle to eliminate path TOCTOU.
    let mut cur_path = tmp_dir.path().join("level-0.bin");
    let mut count = reduce_level_file(initial_file, &cur_path)?;
    let mut level: usize = 1;

    while count > 1 {
        let next_path = tmp_dir.path().join(format!("level-{level}.bin"));
        let next_in = File::open(&cur_path)?;
        count = reduce_level_file(next_in, &next_path)?;
        let _ = std::fs::remove_file(&cur_path);
        cur_path = next_path;
        level += 1;
    }

    let mut f = File::open(&cur_path)?;
    let mut root = [0u8; 32];
    f.read_exact(&mut root)?;
    Ok(root)
}

fn reduce_level_file(in_file: File, out_path: &Path) -> Result<u64, MerkleError> {
    let mut out_opts = std::fs::OpenOptions::new();
    out_opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        out_opts.mode(0o600);
    }
    let out_file = out_opts.open(out_path)?;
    let mut reader = BufReader::with_capacity(1 << 20, in_file);
    let mut writer = BufWriter::with_capacity(1 << 20, out_file);

    let mut pair = [0u8; 64];
    let mut written: u64 = 0;
    let mut bytes_read: u64 = 0;

    loop {
        let mut filled = 0usize;
        while filled < 64 {
            match reader.read(&mut pair[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
        match filled {
            0 => break,
            32 => {
                // Odd trailing node promoted as-is without duplication.
                writer.write_all(&pair[..32])?;
                written += 1;
                break;
            }
            64 => {
                bytes_read += 64;
                let mut left = [0u8; 32];
                let mut right = [0u8; 32];
                left.copy_from_slice(&pair[..32]);
                right.copy_from_slice(&pair[32..64]);
                let p = parent(&left, &right);
                writer.write_all(&p)?;
                written += 1;
            }
            n => {
                return Err(MerkleError::InvalidLeafFileLength(bytes_read + n as u64));
            }
        }
    }

    if written == 0 {
        return Err(MerkleError::InvalidLeafFileLength(0));
    }

    writer.flush()?;
    Ok(written)
}

/// In-memory Merkle tree supporting O(log N) inclusion proofs.
#[derive(Debug, Clone)]
pub struct Tree {
    levels: Vec<Vec<Digest32>>,
    index: HashMap<Digest32, usize>,
}

impl Tree {
    /// Builds an in-memory Merkle tree from leaf hashes, cloning the input and
    /// rejecting empty or duplicate leaf sets.
    pub fn new(leaves: Vec<Digest32>) -> Result<Self, MerkleError> {
        if leaves.is_empty() {
            return Err(MerkleError::EmptyTree);
        }
        let mut index = HashMap::with_capacity(leaves.len());
        for (i, &l) in leaves.iter().enumerate() {
            if index.insert(l, i).is_some() {
                return Err(MerkleError::DuplicateLeaf(i));
            }
        }

        let mut levels = Vec::with_capacity(24);
        levels.push(leaves);

        loop {
            let cur = levels.last().map(Vec::as_slice).unwrap_or(&[]);
            if cur.len() <= 1 {
                break;
            }
            let mut next = Vec::with_capacity(cur.len().div_ceil(2));
            let mut i = 0;
            while i < cur.len() {
                if i + 1 == cur.len() {
                    next.push(cur[i]);
                } else {
                    next.push(parent(&cur[i], &cur[i + 1]));
                }
                i += 2;
            }
            levels.push(next);
        }

        Ok(Self { levels, index })
    }

    /// Returns the Merkle root.
    #[must_use]
    pub fn root(&self) -> Digest32 {
        self.levels[self.levels.len() - 1][0]
    }

    /// Returns the sibling proof path for `leaf_hash`.
    #[must_use]
    pub fn proof(&self, leaf_hash: &Digest32) -> Option<Vec<Digest32>> {
        let mut idx = *self.index.get(leaf_hash)?;
        let mut proof = Vec::with_capacity(self.levels.len().saturating_sub(1));
        for lvl in 0..self.levels.len() - 1 {
            let cur = &self.levels[lvl];
            if idx % 2 == 1 {
                proof.push(cur[idx - 1]);
            } else if idx + 1 < cur.len() {
                proof.push(cur[idx + 1]);
            }
            idx /= 2;
        }
        Some(proof)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.levels.first().map_or(0, Vec::len)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Verifies a Merkle inclusion proof for a pre-hashed leaf.
/// Prefer [`verify_unit_proof`] when verifying `(unit_id, claim_hash)` pairs so
/// callers cannot pass an internal node hash or root directly as a leaf.
#[must_use]
pub fn verify_proof(leaf_hash: &Digest32, root: &Digest32, proof: &[Digest32]) -> bool {
    if proof.len() > MAX_PROOF_DEPTH {
        return false;
    }
    let mut cur = *leaf_hash;
    for sib in proof {
        cur = parent(&cur, sib);
    }
    cur == *root
}

/// Verifies that `(unit_id, claim_hash)` belongs to the batch committed by `root`.
/// Computes the domain-separated leaf internally, preventing internal-node confusion.
#[must_use]
pub fn verify_unit_proof(
    unit_id: &Digest32,
    claim_hash: &Digest32,
    root: &Digest32,
    proof: &[Digest32],
) -> bool {
    let l = leaf(unit_id, claim_hash);
    verify_proof(&l, root, proof)
}

/// Hex-encodes a 32-byte digest in lowercase.
#[must_use]
pub fn root_hex(root: &Digest32) -> String {
    hex::encode(root)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn mk_leaf(n: u32) -> (Digest32, Digest32, Digest32) {
        let mut uid = [0u8; 32];
        let mut ch = [0u8; 32];
        uid[0..4].copy_from_slice(&n.to_be_bytes());
        ch[28..32].copy_from_slice(&(n ^ 0xA5A5_5A5A).to_be_bytes());
        let l = leaf(&uid, &ch);
        (uid, ch, l)
    }

    #[test]
    fn parent_is_commutative_on_8_byte_prefix_tie() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        a[..8].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04]);
        b[..8].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04]);
        a[8] = 0x10;
        b[8] = 0x20;

        assert_eq!(parent(&a, &b), parent(&b, &a));

        let tree = Tree::new(vec![a, b]).expect("tree");
        let root = tree.root();
        let pa = tree.proof(&a).expect("proof a");
        let pb = tree.proof(&b).expect("proof b");
        assert!(verify_proof(&a, &root, &pa));
        assert!(verify_proof(&b, &root, &pb));
    }

    #[test]
    fn streaming_and_in_memory_roots_match_various_sizes() {
        let dir = tempfile::tempdir().expect("tempdir");
        for &n in &[1usize, 2, 3, 4, 5, 7, 16, 17, 100, 1000] {
            let items: Vec<_> = (0..n as u32).map(mk_leaf).collect();
            let leaves: Vec<Digest32> = items.iter().map(|x| x.2).collect();

            let leaves_path = dir.path().join(format!("leaves-{n}.bin"));
            {
                let mut f = File::create(&leaves_path).expect("create");
                for l in &leaves {
                    f.write_all(l).expect("write");
                }
            }

            let stream_root = streaming_root(&leaves_path, dir.path()).expect("streaming");
            let tree = Tree::new(leaves).expect("tree");
            assert_eq!(stream_root, tree.root(), "mismatch for n={n}");

            // Spot-check inclusion proofs (first, middle, last)
            for &idx in &[0, n / 2, n - 1] {
                let (uid, ch, l) = items[idx];
                let proof = tree.proof(&l).expect("proof");
                assert!(verify_unit_proof(&uid, &ch, &stream_root, &proof));

                let mut bad_ch = ch;
                bad_ch[0] ^= 1;
                assert!(!verify_unit_proof(&uid, &bad_ch, &stream_root, &proof));
            }
        }
    }

    #[test]
    fn rejects_empty_and_duplicate_leaves() {
        assert!(matches!(Tree::new(vec![]), Err(MerkleError::EmptyTree)));
        let l = [7u8; 32];
        assert!(matches!(
            Tree::new(vec![l, l]),
            Err(MerkleError::DuplicateLeaf(1))
        ));
    }

    #[test]
    fn rejects_overly_deep_proofs() {
        let a = [1u8; 32];
        let deep = vec![[2u8; 32]; MAX_PROOF_DEPTH + 1];
        assert!(!verify_proof(&a, &a, &deep));
    }

    #[test]
    fn streaming_root_rejects_empty_and_misaligned_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty = dir.path().join("empty.bin");
        File::create(&empty).expect("create");
        assert!(matches!(
            streaming_root(&empty, dir.path()),
            Err(MerkleError::InvalidLeafFileLength(0))
        ));

        let bad = dir.path().join("bad.bin");
        std::fs::write(&bad, [1u8; 70]).expect("write");
        assert!(matches!(
            streaming_root(&bad, dir.path()),
            Err(MerkleError::InvalidLeafFileLength(70))
        ));

        // Direct reduce_level_file reports total observed length on misaligned stream
        let out = dir.path().join("out.bin");
        let err = reduce_level_file(File::open(&bad).expect("open"), &out).unwrap_err();
        assert!(matches!(err, MerkleError::InvalidLeafFileLength(70)));
    }
}
