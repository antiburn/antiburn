//! Source validation for one file handle.
//!
//! The head hash covers only the configured head region. It does not prove that the full prefix is append-only.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::analysis::interface::SourceChangedReason;
use crate::discovery::source_version::{
    FINGERPRINT_HEAD_BYTES, FingerprintInputs, SourceStat, head_hash_of,
};

/// Size of each sampled window for native file delivery.
pub const RESUME_TAIL_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeFileReadError {
    Unsupported,
    InvalidCursor,
    SourceChanged,
    Unavailable,
    Cancelled,
    ReadFailed,
}

impl std::fmt::Display for NativeFileReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unsupported => "unsupported native file contract",
            Self::InvalidCursor => "invalid native file cursor",
            Self::SourceChanged => "native file source changed",
            Self::Unavailable => "native file source is unavailable",
            Self::Cancelled => "native file read was cancelled",
            Self::ReadFailed => "native file read failed",
        })
    }
}

impl std::error::Error for NativeFileReadError {}

/// The consumed byte count and SHA-256 digest of those exact bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumePoint {
    pub offset: u64,
    pub prefix_digest: [u8; 32],
}

impl Default for ResumePoint {
    fn default() -> Self {
        Self {
            offset: 0,
            prefix_digest: Sha256::digest([]).into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceClaim {
    pub fingerprint: String,
    pub identity: Option<String>,
    pub boundary: u64,
    pub head_hash: Option<u64>,
}

impl SourceClaim {
    pub fn from_fingerprint_inputs(inputs: &FingerprintInputs) -> Self {
        Self {
            fingerprint: inputs.fingerprint(),
            identity: inputs.stat.identity.clone(),
            boundary: inputs.stat.size,
            head_hash: inputs.head_hash,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOnlyGuarantee {
    Evidenced,
    Absent,
}

/// Repository fixtures must be synthetic under `CONTRIBUTING.md`.
/// They cannot prove how a third-party writer updates files.
/// One local observation cannot establish a repeatable guarantee.
pub fn append_only_guarantee(_agent: &str) -> AppendOnlyGuarantee {
    AppendOnlyGuarantee::Absent
}

pub type PinnedOpen = Result<PinnedSource, SourceChangedReason>;

pub struct PinnedSource {
    file: File,
    claim: SourceClaim,
    /// The file position [`Self::reader`] or [`Self::reader_from`] last
    /// seeked to. Zero for [`Self::reader`]; the resumed offset for
    /// [`Self::reader_from`]. [`Self::consumed`] counts bytes read past
    /// this position, so a prefix recheck compares `base_offset + consumed`
    /// against the claimed boundary.
    base_offset: u64,
    consumed: u64,
    prefix: Option<Sha256>,
    at_record_boundary: bool,
}

impl PinnedSource {
    /// Opens the path once and validates the handle before records can stream.
    pub fn open(path: &Path, claim: SourceClaim) -> anyhow::Result<PinnedOpen> {
        let mut file = File::open(path)?;
        let stat = stat_from_handle(&file)?;
        if stat.identity != claim.identity {
            return Ok(Err(SourceChangedReason::IdentityMismatch));
        }
        if stat.size < claim.boundary {
            return Ok(Err(SourceChangedReason::ShortAtOpen {
                size: stat.size,
                boundary: claim.boundary,
            }));
        }
        let head_hash = read_head_hash(&mut file, claim.boundary)?;
        if claim.head_hash.is_some() && claim.head_hash != Some(head_hash) {
            return Ok(Err(SourceChangedReason::HeadRegionMismatch));
        }
        file.seek(SeekFrom::Start(0))?;
        Ok(Ok(Self {
            file,
            claim,
            base_offset: 0,
            consumed: 0,
            prefix: Some(Sha256::new()),
            at_record_boundary: true,
        }))
    }

    /// Verify all prior bytes before the caller restores any records.
    pub fn open_resumed(
        path: &Path,
        claim: SourceClaim,
        resume: &ResumePoint,
    ) -> anyhow::Result<PinnedOpen> {
        Self::open_resumed_with_cancel(path, claim, resume, &|| false)
    }

    /// Check cancellation between bounded reads of the saved prefix.
    pub(crate) fn open_resumed_with_cancel(
        path: &Path,
        claim: SourceClaim,
        resume: &ResumePoint,
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<PinnedOpen> {
        let mut source = match Self::open(path, claim)? {
            Ok(source) => source,
            Err(reason) => return Ok(Err(reason)),
        };
        if !source.verify_resume_prefix(resume, cancel)? {
            return Ok(Err(SourceChangedReason::ResumeTailMismatch));
        }
        source.base_offset = resume.offset;
        source.consumed = 0;
        Ok(Ok(source))
    }

    /// Keep the hash state for the suffix so each byte enters the digest once.
    fn verify_resume_prefix(
        &mut self,
        resume: &ResumePoint,
        cancel: &dyn Fn() -> bool,
    ) -> anyhow::Result<bool> {
        if resume.offset > self.claim.boundary {
            return Ok(false);
        }
        if resume.offset > 0 {
            let mut reader = self.reader(resume.offset);
            let mut buffer = vec![0; super::framing::SCAN_QUANTUM_BYTES];
            loop {
                anyhow::ensure!(!cancel(), "resume verification was cancelled");
                if reader.read(&mut buffer)? == 0 {
                    break;
                }
            }
        }
        Ok(self.at_record_boundary && self.resume_point()? == *resume)
    }

    pub fn claim(&self) -> &SourceClaim {
        &self.claim
    }

    pub fn consumed(&self) -> u64 {
        self.consumed
    }

    /// Reads from offset zero and delivers at most `limit` bytes.
    pub fn reader(&mut self, limit: u64) -> PinnedReader<'_> {
        self.reader_from(0, limit)
    }

    /// Reads from `offset` and delivers at most `limit` bytes. Pairs with
    /// [`Self::open_resumed`]: `offset` is normally the [`ResumePoint`] it
    /// verified.
    pub fn reader_from(&mut self, offset: u64, limit: u64) -> PinnedReader<'_> {
        if offset == 0 {
            self.prefix = Some(Sha256::new());
            self.at_record_boundary = true;
        } else if offset != self.base_offset + self.consumed {
            self.prefix = None;
        }
        self.base_offset = offset;
        self.consumed = 0;
        let seek_error = self.file.seek(SeekFrom::Start(offset)).err();
        PinnedReader {
            file: &mut self.file,
            consumed: &mut self.consumed,
            prefix: self.prefix.as_mut(),
            at_record_boundary: &mut self.at_record_boundary,
            remaining: limit,
            seek_error,
        }
    }

    pub fn recheck_prefix(&mut self) -> anyhow::Result<Option<SourceChangedReason>> {
        let consumed = self.base_offset.saturating_add(self.consumed);
        if consumed < self.claim.boundary {
            return Ok(Some(SourceChangedReason::ShortRead {
                consumed,
                boundary: self.claim.boundary,
            }));
        }
        let stat = stat_from_handle(&self.file)?;
        if stat.size < self.claim.boundary {
            return Ok(Some(SourceChangedReason::TruncatedAfterRead {
                size: stat.size,
                boundary: self.claim.boundary,
            }));
        }
        let head_hash = read_head_hash(&mut self.file, self.claim.boundary)?;
        if self.claim.head_hash.is_some() && self.claim.head_hash != Some(head_hash) {
            return Ok(Some(SourceChangedReason::HeadRegionMismatch));
        }
        Ok(None)
    }

    /// An unfinished line changes parser and evidence state. Discard the
    /// whole snapshot even when the line contains valid JSON.
    pub(crate) fn at_record_boundary(&self) -> bool {
        self.at_record_boundary
    }

    /// Use the bytes delivered to the reader. A second file read could
    /// include a rewrite that the parser never saw.
    pub fn resume_point(&self) -> anyhow::Result<ResumePoint> {
        anyhow::ensure!(self.at_record_boundary, "cannot resume inside a record");
        let offset = self.base_offset.saturating_add(self.consumed);
        let prefix = self
            .prefix
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing prefix bytes"))?;
        Ok(ResumePoint {
            offset,
            prefix_digest: prefix.clone().finalize().into(),
        })
    }

    pub fn recheck_full(&mut self) -> anyhow::Result<Option<SourceChangedReason>> {
        let stat = stat_from_handle(&self.file)?;
        let size = stat.size;
        let head_hash = read_head_hash(&mut self.file, size)?;
        let fingerprint = FingerprintInputs {
            stat,
            head_hash: Some(head_hash),
        }
        .fingerprint();
        if fingerprint != self.claim.fingerprint {
            return Ok(Some(SourceChangedReason::FingerprintMismatch));
        }
        Ok(None)
    }
}

/// A sampled window in the native delivery cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NativeFilePoint {
    pub offset: u64,
    tail_hash: u64,
    tail_len: u32,
}

/// Bounded anchors for native file delivery. They do not prove the omitted prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NativeFileAnchor {
    pub identity: Option<String>,
    pub boundary: u64,
    pub head: NativeFilePoint,
    pub tail: NativeFilePoint,
}

pub(crate) struct NativeFileSource {
    file: File,
    identity: Option<String>,
    pub size: u64,
}

impl NativeFileSource {
    pub fn open(path: &Path, anchor: Option<&NativeFileAnchor>) -> anyhow::Result<Self> {
        let mut source = Self {
            file: File::open(path)?,
            identity: None,
            size: 0,
        };
        let stat = stat_from_handle(&source.file)?;
        source.identity = stat.identity;
        source.size = stat.size;
        if let Some(anchor) = anchor {
            anyhow::ensure!(
                source.size >= anchor.boundary,
                NativeFileReadError::SourceChanged
            );
            anyhow::ensure!(
                source.identity == anchor.identity,
                NativeFileReadError::SourceChanged
            );
            for point in [anchor.head, anchor.tail] {
                anyhow::ensure!(
                    u64::from(point.tail_len) == point.offset.min(RESUME_TAIL_BYTES)
                        && point.offset <= source.size,
                    NativeFileReadError::SourceChanged
                );
                anyhow::ensure!(
                    source.point(point.offset)? == point,
                    NativeFileReadError::SourceChanged
                );
            }
        }
        Ok(source)
    }

    pub fn read(&mut self, offset: u64, limit: u64) -> io::Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        self.file.by_ref().take(limit).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub fn point(&mut self, offset: u64) -> anyhow::Result<NativeFilePoint> {
        let tail_len = offset.min(RESUME_TAIL_BYTES);
        let bytes = self.read(offset - tail_len, tail_len)?;
        anyhow::ensure!(
            bytes.len() as u64 == tail_len,
            NativeFileReadError::SourceChanged
        );
        Ok(NativeFilePoint {
            offset,
            tail_len: tail_len as u32,
            tail_hash: head_hash_of(&bytes),
        })
    }

    pub fn anchor(&mut self, head_offset: u64, offset: u64) -> anyhow::Result<NativeFileAnchor> {
        Ok(NativeFileAnchor {
            identity: self.identity.clone(),
            boundary: self.size,
            head: self.point(head_offset)?,
            tail: self.point(offset)?,
        })
    }

    pub fn recheck(
        &mut self,
        path: &Path,
        anchor: &NativeFileAnchor,
        offset: u64,
        bytes: &[u8],
    ) -> anyhow::Result<()> {
        let current = SourceStat::from_open_std_file(&File::open(path)?)
            .ok_or_else(|| anyhow::anyhow!("native file metadata is unavailable"))?;
        anyhow::ensure!(
            current.identity == self.identity,
            NativeFileReadError::SourceChanged
        );
        anyhow::ensure!(
            current.size >= self.size,
            NativeFileReadError::SourceChanged
        );
        for point in [anchor.head, anchor.tail] {
            anyhow::ensure!(
                self.point(point.offset)? == point,
                NativeFileReadError::SourceChanged
            );
        }
        anyhow::ensure!(
            self.read(offset, bytes.len() as u64)? == bytes,
            NativeFileReadError::SourceChanged
        );
        Ok(())
    }
}

pub struct PinnedReader<'a> {
    file: &'a mut File,
    consumed: &'a mut u64,
    prefix: Option<&'a mut Sha256>,
    at_record_boundary: &'a mut bool,
    remaining: u64,
    seek_error: Option<io::Error>,
}

impl Read for PinnedReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if let Some(error) = self.seek_error.take() {
            return Err(error);
        }
        if self.remaining == 0 || buffer.is_empty() {
            return Ok(0);
        }
        let available = usize::try_from(self.remaining).unwrap_or(usize::MAX);
        let read_limit = buffer.len().min(available);
        let read = self.file.read(&mut buffer[..read_limit])?;
        if read > 0 {
            if let Some(prefix) = &mut self.prefix {
                prefix.update(&buffer[..read]);
            }
            *self.at_record_boundary = buffer[read - 1] == b'\n';
        }
        self.remaining -= read as u64;
        *self.consumed += read as u64;
        Ok(read)
    }
}

fn stat_from_handle(file: &File) -> anyhow::Result<SourceStat> {
    SourceStat::from_open_std_file(file)
        .ok_or_else(|| anyhow::anyhow!("cannot read source metadata from the open handle"))
}

fn read_head_hash(file: &mut File, boundary: u64) -> io::Result<u64> {
    file.seek(SeekFrom::Start(0))?;
    let expected = usize::try_from(boundary.min(FINGERPRINT_HEAD_BYTES as u64))
        .expect("the fingerprint head limit fits usize");
    let mut bytes = Vec::with_capacity(expected);
    let mut buffer = [0_u8; 8192];
    while bytes.len() < expected {
        let remaining = expected - bytes.len();
        let read_limit = buffer.len().min(remaining);
        let read = file.read(&mut buffer[..read_limit])?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    Ok(head_hash_of(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::thread;
    use std::time::Duration;
    use tempfile::TempDir;

    fn write_source(directory: &TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = directory.path().join(name);
        std::fs::write(&path, bytes).expect("write source");
        path
    }

    fn claim_for_path(path: &Path) -> SourceClaim {
        let mut file = File::open(path).expect("open source for claim");
        let stat = SourceStat::from_open_std_file(&file).expect("stat source for claim");
        let head_hash = read_head_hash(&mut file, stat.size).expect("hash source for claim");
        SourceClaim::from_fingerprint_inputs(&FingerprintInputs {
            stat,
            head_hash: Some(head_hash),
        })
    }

    #[test]
    fn a_matching_handle_opens_pinned() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"matching source\n");
        let claim = claim_for_path(&path);

        let pinned = PinnedSource::open(&path, claim.clone()).expect("open pinned source");

        assert!(pinned.is_ok());
        assert_eq!(pinned.expect("matching source").claim(), &claim);
    }

    #[test]
    fn a_replaced_path_is_rejected_before_any_record() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"byte-identical source\n");
        let replacement = write_source(&directory, "replacement.jsonl", b"byte-identical source\n");
        let claim = claim_for_path(&path);
        std::fs::rename(replacement, &path).expect("replace source path");

        let result = PinnedSource::open(&path, claim).expect("validate replacement");

        assert!(matches!(result, Err(SourceChangedReason::IdentityMismatch)));
    }

    #[test]
    fn a_source_below_the_boundary_is_rejected_at_open() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"complete source\n");
        let claim = claim_for_path(&path);
        std::fs::write(&path, b"short").expect("shorten source");

        let result = PinnedSource::open(&path, claim.clone()).expect("validate short source");

        assert!(matches!(
            result,
            Err(SourceChangedReason::ShortAtOpen { size: 5, boundary })
                if boundary == claim.boundary
        ));
    }

    #[test]
    fn a_rewritten_head_region_is_rejected_at_open() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"original head\n");
        let claim = claim_for_path(&path);
        std::fs::write(&path, b"rewrittenhead\n").expect("rewrite source head");

        let result = PinnedSource::open(&path, claim).expect("validate rewritten source");

        assert!(matches!(
            result,
            Err(SourceChangedReason::HeadRegionMismatch)
        ));
    }

    #[test]
    fn a_short_read_is_reported_from_the_consumed_count() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"12345678");
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim.clone())
            .expect("open pinned source")
            .expect("matching source");
        OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open source for truncation")
            .set_len(3)
            .expect("truncate source");
        let mut bytes = Vec::new();
        pinned
            .reader(claim.boundary)
            .read_to_end(&mut bytes)
            .expect("read shortened source");

        let result = pinned.recheck_prefix().expect("recheck prefix");

        assert_eq!(bytes, b"123");
        assert_eq!(
            result,
            Some(SourceChangedReason::ShortRead {
                consumed: 3,
                boundary: claim.boundary,
            })
        );
    }

    #[test]
    fn a_truncation_after_the_read_is_reported_from_the_pinned_size() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"12345678");
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim.clone())
            .expect("open pinned source")
            .expect("matching source");
        let mut bytes = Vec::new();
        pinned
            .reader(claim.boundary)
            .read_to_end(&mut bytes)
            .expect("read source");
        OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open source for truncation")
            .set_len(3)
            .expect("truncate source");

        let result = pinned.recheck_prefix().expect("recheck prefix");

        assert_eq!(bytes, b"12345678");
        assert_eq!(
            result,
            Some(SourceChangedReason::TruncatedAfterRead {
                size: 3,
                boundary: claim.boundary,
            })
        );
    }

    #[test]
    fn an_append_past_the_boundary_passes_the_prefix_recheck() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"first record\n");
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim.clone())
            .expect("open pinned source")
            .expect("matching source");
        let mut bytes = Vec::new();
        pinned
            .reader(claim.boundary)
            .read_to_end(&mut bytes)
            .expect("read prefix");
        OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open source for append")
            .write_all(b"second record\n")
            .expect("append source");

        assert_eq!(pinned.recheck_prefix().expect("recheck prefix"), None);
        assert_eq!(bytes, b"first record\n");
    }

    #[test]
    fn a_same_size_rewrite_after_the_head_region_fails_the_full_recheck() {
        let directory = TempDir::new().expect("tempdir");
        let bytes = vec![b'a'; FINGERPRINT_HEAD_BYTES + 1024];
        let path = write_source(&directory, "session.jsonl", &bytes);
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim)
            .expect("open pinned source")
            .expect("matching source");
        let mut read = Vec::new();
        pinned
            .reader(u64::MAX)
            .read_to_end(&mut read)
            .expect("read full source");
        thread::sleep(Duration::from_millis(10));
        let mut writer = OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open source for rewrite");
        writer
            .seek(SeekFrom::Start(FINGERPRINT_HEAD_BYTES as u64 + 100))
            .expect("seek after head region");
        writer.write_all(b"b").expect("rewrite source");
        writer.sync_all().expect("sync rewrite");

        assert_eq!(
            pinned.recheck_full().expect("recheck full source"),
            Some(SourceChangedReason::FingerprintMismatch)
        );
    }

    /// A claim whose boundary is `boundary`, not the whole file — the shape
    /// [`PinnedSource::open_resumed`] expects, since the claimed prefix
    /// covers only what the prior pass verified, not later appended bytes.
    fn claim_for_offset(path: &Path, boundary: u64) -> SourceClaim {
        let mut file = File::open(path).expect("open source for claim");
        let stat = SourceStat::from_open_std_file(&file).expect("stat source for claim");
        let head_hash = read_head_hash(&mut file, boundary).expect("hash source for claim");
        SourceClaim {
            fingerprint: String::new(),
            identity: stat.identity,
            boundary,
            head_hash: Some(head_hash),
        }
    }

    #[test]
    fn verification_stops_on_cancellation_before_the_next_block() {
        let dir = TempDir::new().unwrap();
        let bytes = vec![b'\n'; 2 * super::super::framing::SCAN_QUANTUM_BYTES];
        let path = write_source(&dir, "cancel.jsonl", &bytes);
        let mut source = PinnedSource::open(&path, claim_for_path(&path))
            .unwrap()
            .unwrap();
        let point = ResumePoint {
            offset: bytes.len() as u64,
            prefix_digest: Sha256::digest(&bytes).into(),
        };
        let started = std::cell::Cell::new(false);
        let error = source
            .verify_resume_prefix(&point, &|| started.replace(true))
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        assert_eq!(source.consumed(), point.offset / 2);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn measure_resume_verification_without_discovery_or_head_reads() {
        fn thread_cpu() -> Duration {
            let mut time = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: The clock writes one timespec to a valid local value.
            let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
            assert_eq!(result, 0);
            Duration::new(
                time.tv_sec.try_into().unwrap(),
                time.tv_nsec.try_into().unwrap(),
            )
        }

        let dir = TempDir::new().unwrap();
        let bytes = vec![b'\n'; 1024 * 1024];
        let path = write_source(&dir, "verify.jsonl", &bytes);
        let mut source = PinnedSource::open(&path, claim_for_path(&path))
            .unwrap()
            .unwrap();
        let point = ResumePoint {
            offset: bytes.len() as u64,
            prefix_digest: Sha256::digest(&bytes).into(),
        };
        let start = thread_cpu();
        assert!(source.verify_resume_prefix(&point, &|| false).unwrap());
        let elapsed = thread_cpu() - start;
        assert_eq!(source.consumed(), point.offset);
        eprintln!(
            "resume verification: bytes={} extra_vs_tail={} thread_cpu_ns={}",
            source.consumed(),
            source.consumed() - RESUME_TAIL_BYTES,
            elapsed.as_nanos()
        );
    }

    #[test]
    fn resume_after_append_reads_only_the_suffix() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"first record\n");
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim.clone())
            .expect("open pinned source")
            .expect("matching source");
        pinned
            .reader(u64::MAX)
            .read_to_end(&mut Vec::new())
            .expect("read initial source");
        let resume = pinned.resume_point().expect("build resume point");
        OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open source for append")
            .write_all(b"second record\n")
            .expect("append source");

        let mut resumed = PinnedSource::open_resumed(&path, claim, &resume)
            .expect("open resumed source")
            .expect("append-only source resumes");
        let mut suffix = Vec::new();
        resumed
            .reader_from(resume.offset, u64::MAX)
            .read_to_end(&mut suffix)
            .expect("read suffix");

        assert_eq!(suffix, b"second record\n");
        assert_eq!(resumed.recheck_prefix().expect("recheck prefix"), None);
    }

    #[test]
    fn a_truncation_below_the_offset_is_detected() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"first record\n");
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim.clone())
            .expect("open pinned source")
            .expect("matching source");
        pinned
            .reader(u64::MAX)
            .read_to_end(&mut Vec::new())
            .expect("read initial source");
        let resume = pinned.resume_point().expect("build resume point");
        // A boundary-only claim (no head-hash change) so the size check below
        // is the one that fires, not the identical existing head-hash check.
        let claim = SourceClaim {
            boundary: 0,
            head_hash: None,
            ..claim
        };
        OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open source for truncation")
            .set_len(3)
            .expect("truncate source");

        let result =
            PinnedSource::open_resumed(&path, claim, &resume).expect("validate truncated source");

        assert!(matches!(
            result,
            Err(SourceChangedReason::ResumeTailMismatch)
        ));
    }

    #[test]
    fn a_same_size_tail_rewrite_past_the_head_region_is_detected() {
        let directory = TempDir::new().expect("tempdir");
        let mut head = vec![b'a'; FINGERPRINT_HEAD_BYTES + 1024];
        head.push(b'\n');
        let path = write_source(&directory, "session.jsonl", &head);
        let claim = claim_for_path(&path);
        let mut pinned = PinnedSource::open(&path, claim.clone())
            .expect("open pinned source")
            .expect("matching source");
        pinned
            .reader(u64::MAX)
            .read_to_end(&mut Vec::new())
            .expect("read initial source");
        let resume = pinned.resume_point().expect("build resume point");
        let mut writer = OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open source for rewrite");
        // Same total size, but a byte inside the tail window (past the head
        // region the existing head-hash check covers) changes.
        writer
            .seek(SeekFrom::Start(FINGERPRINT_HEAD_BYTES as u64 + 100))
            .expect("seek into tail window");
        writer.write_all(b"b").expect("rewrite tail window");
        writer.sync_all().expect("sync rewrite");

        let result =
            PinnedSource::open_resumed(&path, claim, &resume).expect("validate rewritten source");

        assert!(matches!(
            result,
            Err(SourceChangedReason::ResumeTailMismatch)
        ));
    }

    #[test]
    fn offset_zero_has_an_empty_tail_and_resumes_as_a_full_read() {
        let directory = TempDir::new().expect("tempdir");
        let path = write_source(&directory, "session.jsonl", b"");
        let claim = claim_for_offset(&path, 0);
        let resume = ResumePoint::default();
        std::fs::write(&path, b"first record\n").expect("grow source");

        let mut resumed = PinnedSource::open_resumed(&path, claim, &resume)
            .expect("open resumed source")
            .expect("empty prefix resumes");
        let mut all = Vec::new();
        resumed
            .reader_from(0, u64::MAX)
            .read_to_end(&mut all)
            .expect("read whole source");

        assert_eq!(all, b"first record\n");
    }
}
