use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use file_id::FileId;

/// Which file a stored offset belongs to: the volume plus the file's id on
/// it (device + inode on Unix, volume serial + file id on Windows). A path
/// whose identity changed was replaced, so its offset no longer applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume: u64,
    pub index: u128,
}

impl FileIdentity {
    /// Reads the identity of the file at `path` from file metadata; no file
    /// content is read.
    pub fn of(path: &Path) -> io::Result<Self> {
        Ok(match file_id::get_file_id(path)? {
            FileId::Inode {
                device_id,
                inode_number,
            } => Self {
                volume: device_id,
                index: inode_number.into(),
            },
            FileId::LowRes {
                volume_serial_number,
                file_index,
            } => Self {
                volume: volume_serial_number.into(),
                index: file_index.into(),
            },
            FileId::HighRes {
                volume_serial_number,
                file_id,
            } => Self {
                volume: volume_serial_number,
                index: file_id,
            },
        })
    }
}

/// How far one file has been ingested: every byte before `offset` ends in a
/// complete line that has been delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    pub offset: u64,
    pub identity: FileIdentity,
    /// [`check_hash`] of the [`CHECK`] bytes before `offset` (all of them
    /// when there are fewer); `None` for a checkpoint stored before this
    /// existed, which is trusted once and then gets one. A grown file whose
    /// bytes there differ was truncated and regrown past `offset` (#209),
    /// which neither size nor identity tells from an append.
    pub check: Option<u64>,
}

/// How many bytes before an offset tell a transcript that grew from one
/// truncated and regrown past its old length (#137, #209), which no size,
/// mtime or identity tells apart. Every record of a session ends in the same
/// fields (`cwd`, `sessionId`, `version`, `gitBranch`), so a short window
/// matches any record's end; on the real store (2026-12) a record's `uuid`
/// sits a median ~400 B and a p99 ~20 KB before its end, so one page reaches
/// it for ~96% of records and otherwise lies in the record's own content. The
/// cost is one page per grown transcript per read.
pub(crate) const CHECK: usize = 4096;

/// The last [`CHECK`] bytes (at least) before an offset, for the tailer's
/// checkpoints and the discovery scanner alike. Only each line's own last
/// [`CHECK`] bytes are copied, so a long line costs no more than a short one.
#[derive(Debug, Default)]
pub(crate) struct CheckWindow {
    bytes: Vec<u8>,
}

impl CheckWindow {
    /// Reads the [`CHECK`] bytes before `offset` (all of them when there are
    /// fewer), leaving `file` at `offset`. A file that shrank under the read
    /// gives a short window.
    pub fn read_before(file: &mut (impl Read + Seek), offset: u64) -> io::Result<Self> {
        let start = offset.saturating_sub(CHECK as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(offset - start).read_to_end(&mut bytes)?;
        Ok(Self { bytes })
    }

    /// The bytes held: what [`Self::read_before`] read, until a push.
    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Moves the window past `line`, the bytes that follow it.
    pub fn push(&mut self, line: &[u8]) {
        self.bytes
            .extend_from_slice(&line[line.len().saturating_sub(CHECK)..]);
        if self.bytes.len() > 2 * CHECK {
            self.bytes.drain(..self.bytes.len() - CHECK);
        }
    }

    /// The hash of the last [`CHECK`] bytes (all of them when there are
    /// fewer).
    pub fn hash(&self) -> u64 {
        check_hash(self.last())
    }

    /// Like [`Self::hash`] for a check held only in memory, never stored, so
    /// std may change it between toolchains: a cold discovery pass takes one
    /// per transcript, and FNV-1a's byte at a time showed there (#211).
    pub fn memory_hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        hasher.write(self.last());
        hasher.finish()
    }

    fn last(&self) -> &[u8] {
        &self.bytes[self.bytes.len().saturating_sub(CHECK)..]
    }
}

/// A hash of `bytes` that is stable across toolchains (FNV-1a), because it
/// is stored.
fn check_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A [`Checkpoint`] per transcript path. The tailer starts from the store's
/// committed offsets and then tracks how far it has delivered in memory.
pub type Offsets = HashMap<PathBuf, Checkpoint>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tail::test_dir;
    use std::fs;

    #[test]
    fn identity_is_stable_per_file_and_differs_between_files() {
        let dir = test_dir("identity");
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, "x").expect("write");
        fs::write(&b, "x").expect("write");
        let id_a = FileIdentity::of(&a).expect("id a");
        fs::write(&a, "longer now").expect("rewrite in place");
        assert_eq!(FileIdentity::of(&a).expect("id a again"), id_a);
        assert_ne!(FileIdentity::of(&b).expect("id b"), id_a);
        assert!(FileIdentity::of(&dir.join("missing")).is_err());
        fs::remove_dir_all(dir).expect("cleanup");
    }

    /// The published FNV-1a 64 vectors: stores hold this hash
    /// (`offsets.check_hash`), so another one would re-read every transcript
    /// that grows.
    #[test]
    fn the_stored_hash_is_fnv_1a() {
        assert_eq!(check_hash(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(check_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(check_hash(b"foobar"), 0x8594_4171_f739_67e8);
    }

    /// Lines longer and shorter than the window, pushed one by one, hash as
    /// the last [`CHECK`] bytes of the whole, and so does a window read back
    /// from the file.
    #[test]
    fn a_window_hashes_the_last_bytes_however_they_arrived() {
        let lines = [
            vec![b'a'; 10],
            vec![b'b'; 3 * CHECK],
            vec![b'c'; CHECK - 1],
            vec![b'd'; 700],
            vec![b'e'; CHECK],
            vec![b'f'; 5],
        ];
        let mut pushed = CheckWindow::default();
        let mut whole = Vec::new();
        for line in &lines {
            pushed.push(line);
            whole.extend_from_slice(line);
            let last = &whole[whole.len().saturating_sub(CHECK)..];
            assert_eq!(pushed.hash(), check_hash(last), "after {}", whole.len());

            let mut file = io::Cursor::new(&whole);
            let offset = whole.len() as u64;
            let read = CheckWindow::read_before(&mut file, offset).expect("read");
            assert_eq!(read.len(), last.len() as u64);
            assert_eq!(read.hash(), pushed.hash());
            assert_eq!(read.memory_hash(), pushed.memory_hash());
            assert_eq!(file.position(), offset, "left at the offset");
        }
    }

    fn memory_hash_of(bytes: &[u8]) -> u64 {
        let mut window = CheckWindow::default();
        window.push(bytes);
        window.memory_hash()
    }

    /// Two edits a word apart must not cancel out: a rotate-and-multiply
    /// hash carries the top bit of one word into bit 4 of the next, so
    /// flipping both left it unchanged whatever the content.
    #[test]
    fn the_in_memory_hash_sees_a_flip_in_a_word_and_the_next() {
        let bytes: Vec<u8> = (0..CHECK).map(|i| (i * 31 % 251) as u8).collect();
        let same = memory_hash_of(&bytes);
        for word in (0..CHECK - 8).step_by(8) {
            let mut edited = bytes.clone();
            edited[word + 7] ^= 1 << 7;
            edited[word + 8] ^= 1 << 4;
            assert_ne!(memory_hash_of(&edited), same, "word at {word}");
        }
    }

    #[test]
    fn the_in_memory_hash_sees_words_swapped() {
        let bytes: Vec<u8> = (0..CHECK).map(|i| (i / 8 % 251) as u8).collect();
        let same = memory_hash_of(&bytes);
        for word in (0..CHECK - 8).step_by(8) {
            let mut edited = bytes.clone();
            edited[word..word + 16].rotate_left(8);
            assert_ne!(memory_hash_of(&edited), same, "words at {word}");
        }
    }

    #[test]
    fn the_in_memory_hash_sees_a_run_of_nuls_change_length() {
        let hashes: std::collections::HashSet<u64> =
            (0..=64).map(|len| memory_hash_of(&vec![0; len])).collect();
        assert_eq!(hashes.len(), 65);
    }

    /// Any one byte changed, wherever it sits in the window, and any length
    /// (whole words or not) gives another in-memory hash; a byte before the
    /// window gives the same.
    #[test]
    fn the_in_memory_hash_tells_every_byte_of_the_window_apart() {
        let hash = memory_hash_of;
        for len in [1, 7, 8, 9, 700, CHECK] {
            let mut bytes = vec![b'a'; len];
            let same = hash(&bytes);
            for i in 0..len {
                bytes[i] = b'b';
                assert_ne!(hash(&bytes), same, "byte {i} of {len}");
                bytes[i] = b'a';
            }
            assert_ne!(hash(&bytes[1..]), same, "one byte fewer than {len}");
        }

        let mut window = CheckWindow::default();
        window.push(b"before");
        window.push(&[b'a'; CHECK]);
        assert_eq!(window.memory_hash(), hash(&[b'a'; CHECK]));
    }

    #[test]
    fn a_window_read_past_the_end_of_a_shrunk_file_comes_back_short() {
        let mut file = io::Cursor::new(b"abc");
        let read = CheckWindow::read_before(&mut file, 10).expect("read");
        assert_eq!(read.len(), 3);
    }
}
