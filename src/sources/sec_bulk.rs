//! Nightly bulk SEC archive streaming (`companyfacts.zip` + `submissions.zip`),
//! normalized SQLite bulk store (`SecBulkStore`), bounded archive downloads,
//! and incremental daily index delta parsing (`master.idx` / `xbrl.idx`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crc32fast::Hasher as Crc32Hasher;
use flate2::bufread::DeflateDecoder;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use rust_decimal::Decimal;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::model::{
    Dataset, FilingEvidence, sha256, validate_date, validate_hash, validate_timestamp,
};

use super::transport::{Request, Service};

pub const MAX_BULK_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_BULK_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const SEC_BULK_COMPANYFACTS_URL: &str =
    "https://www.sec.gov/Archives/edgar/daily-index/xbrl/companyfacts.zip";
pub const SEC_BULK_SUBMISSIONS_URL: &str =
    "https://www.sec.gov/Archives/edgar/daily-index/bulkdata/submissions.zip";

const ZIP_LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP_DATA_DESC_SIG: u32 = 0x0807_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;
const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;
const ZIP_FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
const ZIP_FLAG_UNSUPPORTED_CRYPTO: u16 = 0x0060;
const MAX_ZIP_MEMBERS: usize = 2_000_000;
const MAX_ZIP_HEADER_STEPS: usize = MAX_ZIP_MEMBERS.saturating_add(1);
const MAX_ZIP_EXTRA_FIELDS: usize = 16_384;
const MAX_ZIP_NAME_BYTES: usize = 256;
const IO_CHUNK_BYTES: usize = 32 * 1024;
const MAX_ENTRY_READ_STEPS: u64 = MAX_BULK_ENTRY_BYTES.saturating_add(1);
const MAX_ARCHIVE_READ_STEPS: u64 = MAX_BULK_ARCHIVE_BYTES.saturating_add(1);
const BULK_TX_BATCH_SIZE: usize = 250;
const ZIP_BUF_CAPACITY: usize = 1024 * 1024;
const MAX_SUBMISSION_ROWS: usize = 50_000;
const MAX_FILINGS_PER_CIK: usize = 100_000;
const MAX_CONCEPTS_PER_TAXONOMY: usize = 20_000;
const MAX_UNITS_PER_CONCEPT: usize = 64;
const MAX_FACT_ROWS_PER_UNIT: usize = 100_000;
const MAX_FACTS_PER_CIK: usize = 500_000;
const MAX_DAILY_INDEX_HEADER_LINES: usize = 1_024;
const MAX_DAILY_INDEX_ROWS: usize = 500_000;
const MAX_DAILY_INDEX_LINES: usize = 1_000_000;
const BULK_DB_VERSION: u32 = 1;

static TMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const BULK_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sec_bulk_watermarks (
    feed TEXT PRIMARY KEY, last_date TEXT NOT NULL, source_url TEXT NOT NULL,
    archive_sha256 TEXT, updated_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sec_bulk_issuers (
    cik TEXT PRIMARY KEY CHECK(length(cik) = 10), entity_name TEXT NOT NULL,
    sic TEXT, sic_description TEXT, submissions_sha256 TEXT, facts_sha256 TEXT, updated_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sec_bulk_filings (
    cik TEXT NOT NULL REFERENCES sec_bulk_issuers(cik) ON DELETE CASCADE,
    accession TEXT NOT NULL, form TEXT NOT NULL, filing_date TEXT NOT NULL,
    report_date TEXT, primary_document TEXT NOT NULL, items TEXT,
    amended_annual INTEGER NOT NULL, non_reliance INTEGER NOT NULL, PRIMARY KEY(cik, accession)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sec_bulk_filings_cik_date ON sec_bulk_filings(cik, filing_date);
CREATE TABLE IF NOT EXISTS sec_bulk_facts (
    cik TEXT NOT NULL REFERENCES sec_bulk_issuers(cik) ON DELETE CASCADE,
    taxonomy TEXT NOT NULL, concept TEXT NOT NULL, unit TEXT NOT NULL, row_index INTEGER NOT NULL,
    accession TEXT NOT NULL, filed TEXT NOT NULL, end_date TEXT NOT NULL, start_date TEXT,
    form TEXT NOT NULL, fp TEXT, fy INTEGER, val TEXT NOT NULL,
    PRIMARY KEY(cik, taxonomy, concept, unit, row_index)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sec_bulk_facts_cik_end ON sec_bulk_facts(cik, end_date);
CREATE INDEX IF NOT EXISTS sec_bulk_facts_cik_concept ON sec_bulk_facts(cik, concept);";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkFeed {
    Submissions,
    CompanyFacts,
}

impl BulkFeed {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submissions => "submissions",
            Self::CompanyFacts => "companyfacts",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DailyIndexFeed {
    Master,
    Xbrl,
}

impl DailyIndexFeed {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::Xbrl => "xbrl",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorFormat {
    Zip32,
    Zip64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatermarkUpdate<'a> {
    pub feed: BulkFeed,
    pub last_date: &'a str,
    pub source_url: &'a str,
    pub archive_sha256: Option<&'a str>,
    pub updated_at: &'a str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkIngestStats {
    pub issuers_processed: usize,
    pub filings_upserted: usize,
    pub facts_upserted: usize,
    pub skipped_entries: usize,
    pub archive_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkIssuerRecord {
    pub cik: String,
    pub entity_name: String,
    pub sic: Option<String>,
    pub sic_description: Option<String>,
    pub submissions_sha256: Option<String>,
    pub facts_sha256: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkFactRow {
    pub cik: String,
    pub taxonomy: String,
    pub concept: String,
    pub unit: String,
    pub row_index: usize,
    pub accession: String,
    pub filed: String,
    pub end_date: String,
    pub start_date: Option<String>,
    pub form: String,
    pub fp: Option<String>,
    pub fy: Option<i32>,
    pub val: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkWatermark {
    pub feed: String,
    pub last_date: String,
    pub source_url: String,
    pub archive_sha256: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadedArchive {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DeltaTrigger {
    Annual,
    Quarterly,
    PossibleNonReliance8K,
    CorporateEventForm10,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DailyDelta {
    pub index_date: String,
    pub total_rows: usize,
    pub affected_ciks: BTreeMap<String, BTreeSet<DeltaTrigger>>,
}

struct ZipLocalHeader {
    flags: u16,
    method: u16,
    crc: u32,
    comp_size: u64,
    uncomp_size: u64,
    name: String,
    is_zip64_desc: bool,
}

/// Streams ZIP local file entries sequentially with O(largest entry) memory.
pub fn stream_zip_members<R: BufRead>(
    reader: R,
    on_member: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<usize> {
    stream_zip_members_with_limit(reader, MAX_BULK_ENTRY_BYTES, on_member)
}

fn stream_zip_members_with_limit<R: BufRead>(
    mut reader: R,
    max_entry_bytes: u64,
    mut on_member: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<usize> {
    let mut payload_buf = Vec::new();
    let mut count = 0_usize;
    for _ in 0..MAX_ZIP_HEADER_STEPS {
        let sig = u32::from_le_bytes(read_exact_arr(&mut reader)?);
        match sig {
            ZIP_LOCAL_HEADER_SIG => {}
            ZIP_CENTRAL_DIR_SIG | ZIP_EOCD_SIG | ZIP64_EOCD_SIG => return Ok(count),
            _ => {
                return Err(Error::Integrity(format!(
                    "unexpected ZIP signature 0x{sig:08x}"
                )));
            }
        }
        if count >= MAX_ZIP_MEMBERS {
            return Err(Error::Limit("ZIP member count exceeds ceiling".into()));
        }
        let hdr = read_zip_local_header(&mut reader)?;
        payload_buf.clear();
        let actual_crc =
            read_zip_entry_payload(&mut reader, &hdr, max_entry_bytes, &mut payload_buf)?;
        let has_descriptor = (hdr.flags & ZIP_FLAG_DATA_DESCRIPTOR) != 0;
        if !has_descriptor && actual_crc != hdr.crc {
            return Err(Error::Integrity(format!(
                "ZIP CRC-32 mismatch for {}: expected 0x{:08x}, got 0x{actual_crc:08x}",
                hdr.name, hdr.crc
            )));
        }
        on_member(&hdr.name, &payload_buf)?;
        count = count
            .checked_add(1)
            .ok_or_else(|| Error::Limit("ZIP member overflow".into()))?;
    }
    Err(Error::Limit("ZIP member count exceeds ceiling".into()))
}

fn read_zip_local_header(reader: &mut impl BufRead) -> Result<ZipLocalHeader> {
    let hdr: [u8; 26] = read_exact_arr(reader)?;
    let flags = u16::from_le_bytes(slice_arr(&hdr, 2)?);
    let method = u16::from_le_bytes(slice_arr(&hdr, 4)?);
    let crc = u32::from_le_bytes(slice_arr(&hdr, 10)?);
    let comp_32 = u32::from_le_bytes(slice_arr(&hdr, 14)?);
    let uncomp_32 = u32::from_le_bytes(slice_arr(&hdr, 18)?);
    let name_len = usize::from(u16::from_le_bytes(slice_arr(&hdr, 22)?));
    let extra_len = usize::from(u16::from_le_bytes(slice_arr(&hdr, 24)?));

    validate_zip_flags_and_method(flags, method)?;
    let name = read_zip_name(reader, name_len)?;
    let extra = read_exact_vec(reader, extra_len)?;
    let (zip64_present, comp_64, uncomp_64) = parse_zip64_extra(&extra, comp_32, uncomp_32)?;
    let comp_size = match comp_64 {
        Some(v) => v,
        None => u64::from(comp_32),
    };
    let uncomp_size = match uncomp_64 {
        Some(v) => v,
        None => u64::from(uncomp_32),
    };
    let is_zip64_desc = zip64_present || comp_32 == u32::MAX || uncomp_32 == u32::MAX;
    Ok(ZipLocalHeader {
        flags,
        method,
        crc,
        comp_size,
        uncomp_size,
        name,
        is_zip64_desc,
    })
}

fn read_zip_entry_payload(
    reader: &mut impl BufRead,
    hdr: &ZipLocalHeader,
    max_entry_bytes: u64,
    payload_buf: &mut Vec<u8>,
) -> Result<u32> {
    let has_descriptor = (hdr.flags & ZIP_FLAG_DATA_DESCRIPTOR) != 0;
    if !has_descriptor {
        if hdr.uncomp_size > max_entry_bytes {
            return Err(Error::Limit(format!(
                "ZIP member {} exceeds limit",
                hdr.name
            )));
        }
        if hdr.method == ZIP_METHOD_STORE && hdr.comp_size != hdr.uncomp_size {
            return Err(Error::Integrity(format!(
                "ZIP Store size mismatch: {}",
                hdr.name
            )));
        }
    }
    if has_descriptor {
        let format = if hdr.is_zip64_desc {
            DescriptorFormat::Zip64
        } else {
            DescriptorFormat::Zip32
        };
        decode_descriptor_deflate(reader, max_entry_bytes, format, payload_buf)
    } else if hdr.method == ZIP_METHOD_STORE {
        read_store_entry(reader, hdr.comp_size, payload_buf)
    } else {
        decode_known_deflate(
            reader,
            hdr.comp_size,
            hdr.uncomp_size,
            max_entry_bytes,
            payload_buf,
        )
    }
}

fn validate_zip_flags_and_method(flags: u16, method: u16) -> Result<()> {
    if (flags & ZIP_FLAG_ENCRYPTED) != 0 || (flags & ZIP_FLAG_UNSUPPORTED_CRYPTO) != 0 {
        return Err(Error::Integrity(
            "encrypted ZIP members are unsupported".into(),
        ));
    }
    if method != ZIP_METHOD_STORE && method != ZIP_METHOD_DEFLATE {
        return Err(Error::Integrity(format!("unsupported ZIP method {method}")));
    }
    if method == ZIP_METHOD_STORE && (flags & ZIP_FLAG_DATA_DESCRIPTOR) != 0 {
        return Err(Error::Integrity(
            "ZIP Store entry cannot use data descriptor".into(),
        ));
    }
    Ok(())
}

fn read_zip_name(reader: &mut impl BufRead, len: usize) -> Result<String> {
    if len == 0 || len > MAX_ZIP_NAME_BYTES {
        return Err(Error::Integrity(
            "invalid ZIP member filename length".into(),
        ));
    }
    let bytes = read_exact_vec(reader, len)?;
    let name = std::str::from_utf8(&bytes)
        .map_err(|_| Error::Integrity("ZIP member filename is not UTF-8".into()))?;
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
        || name.chars().any(char::is_control)
    {
        return Err(Error::Integrity(format!("unsafe ZIP member name: {name}")));
    }
    Ok(name.to_owned())
}

fn parse_zip64_extra(
    extra: &[u8],
    comp_32: u32,
    uncomp_32: u32,
) -> Result<(bool, Option<u64>, Option<u64>)> {
    let mut pos = 0_usize;
    for _ in 0..MAX_ZIP_EXTRA_FIELDS {
        let Some(header_end) = pos.checked_add(4) else {
            return Err(Error::Integrity("ZIP extra offset".into()));
        };
        if header_end > extra.len() {
            return if comp_32 == u32::MAX || uncomp_32 == u32::MAX {
                Err(Error::Integrity("missing Zip64 extra field".into()))
            } else {
                Ok((false, None, None))
            };
        }
        let id = u16::from_le_bytes(slice_arr(extra, pos)?);
        let size_off = pos
            .checked_add(2)
            .ok_or_else(|| Error::Integrity("ZIP extra offset".into()))?;
        let size = usize::from(u16::from_le_bytes(slice_arr(extra, size_off)?));
        let data_end = header_end
            .checked_add(size)
            .ok_or_else(|| Error::Integrity("ZIP extra overflow".into()))?;
        let chunk = extra
            .get(header_end..data_end)
            .ok_or_else(|| Error::Integrity("truncated ZIP extra".into()))?;
        if id == ZIP64_EXTRA_ID {
            return parse_zip64_sizes(chunk, comp_32, uncomp_32);
        }
        pos = data_end;
    }
    Err(Error::Limit("ZIP extra field count exceeds ceiling".into()))
}

fn parse_zip64_sizes(
    chunk: &[u8],
    comp_32: u32,
    uncomp_32: u32,
) -> Result<(bool, Option<u64>, Option<u64>)> {
    let mut off = 0_usize;
    let uncomp = if uncomp_32 == u32::MAX {
        let v = u64::from_le_bytes(slice_arr(chunk, off)?);
        off = off
            .checked_add(8)
            .ok_or_else(|| Error::Integrity("Zip64 offset".into()))?;
        Some(v)
    } else {
        None
    };
    let comp = (comp_32 == u32::MAX)
        .then(|| slice_arr(chunk, off).map(u64::from_le_bytes))
        .transpose()?;
    Ok((true, comp, uncomp))
}

fn read_store_entry(reader: &mut impl BufRead, size: u64, out: &mut Vec<u8>) -> Result<u32> {
    if size > MAX_BULK_ENTRY_BYTES {
        return Err(Error::Limit("ZIP Store entry exceeds ceiling".into()));
    }
    let cap = usize::try_from(size).map_err(|_| Error::Limit("ZIP entry size overflow".into()))?;
    out.try_reserve(cap)
        .map_err(|_| Error::Limit("ZIP entry allocation failed".into()))?;
    let mut limited = reader.by_ref().take(size);
    let mut hasher = Crc32Hasher::new();
    let mut chunk = [0_u8; IO_CHUNK_BYTES];
    let mut read_total = 0_u64;
    for _ in 0..MAX_ENTRY_READ_STEPS {
        let n = limited.read(&mut chunk)?;
        if n == 0 {
            if read_total != size {
                return Err(Error::Integrity("truncated ZIP Store member".into()));
            }
            return Ok(hasher.finalize());
        }
        let slice = chunk
            .get(..n)
            .ok_or_else(|| Error::Integrity("invalid read length".into()))?;
        hasher.update(slice);
        out.extend_from_slice(slice);
        read_total = read_total
            .checked_add(u64::try_from(n).map_err(|_| Error::Limit("read count".into()))?)
            .ok_or_else(|| Error::Limit("ZIP byte counter overflow".into()))?;
    }
    Err(Error::Limit("ZIP Store read step ceiling".into()))
}

fn decode_known_deflate(
    reader: &mut impl BufRead,
    comp_size: u64,
    uncomp_size: u64,
    max_entry_bytes: u64,
    out: &mut Vec<u8>,
) -> Result<u32> {
    let mut limited = reader.by_ref().take(comp_size);
    let (crc, total_in, total_out) = drain_deflate(&mut limited, max_entry_bytes, out)?;
    if total_in != comp_size || limited.limit() != 0 || total_out != uncomp_size {
        return Err(Error::Integrity("ZIP Deflate size mismatch".into()));
    }
    Ok(crc)
}

fn decode_descriptor_deflate(
    reader: &mut impl BufRead,
    max_entry_bytes: u64,
    format: DescriptorFormat,
    out: &mut Vec<u8>,
) -> Result<u32> {
    let (actual_crc, actual_comp, actual_uncomp) = drain_deflate(reader, max_entry_bytes, out)?;
    let first = u32::from_le_bytes(read_exact_arr(reader)?);
    let desc_crc = if first == ZIP_DATA_DESC_SIG {
        u32::from_le_bytes(read_exact_arr(reader)?)
    } else {
        first
    };
    let (desc_comp, desc_uncomp) = match format {
        DescriptorFormat::Zip64 => (
            u64::from_le_bytes(read_exact_arr(reader)?),
            u64::from_le_bytes(read_exact_arr(reader)?),
        ),
        DescriptorFormat::Zip32 => (
            u64::from(u32::from_le_bytes(read_exact_arr(reader)?)),
            u64::from(u32::from_le_bytes(read_exact_arr(reader)?)),
        ),
    };
    if desc_crc != actual_crc || desc_comp != actual_comp || desc_uncomp != actual_uncomp {
        return Err(Error::Integrity("ZIP data descriptor mismatch".into()));
    }
    Ok(actual_crc)
}

fn drain_deflate(
    reader: &mut impl BufRead,
    max_entry_bytes: u64,
    out: &mut Vec<u8>,
) -> Result<(u32, u64, u64)> {
    if max_entry_bytes > MAX_BULK_ENTRY_BYTES {
        return Err(Error::Limit(
            "ZIP deflate entry limit exceeds ceiling".into(),
        ));
    }
    let mut decoder = DeflateDecoder::new(reader);
    let mut hasher = Crc32Hasher::new();
    let mut chunk = [0_u8; IO_CHUNK_BYTES];
    let mut total_out = 0_u64;
    for _ in 0..MAX_ENTRY_READ_STEPS {
        let n = decoder.read(&mut chunk)?;
        if n == 0 {
            return Ok((hasher.finalize(), decoder.total_in(), total_out));
        }
        let n_u64 = u64::try_from(n).map_err(|_| Error::Limit("deflate read length".into()))?;
        total_out = total_out
            .checked_add(n_u64)
            .ok_or_else(|| Error::Limit("deflate uncompressed overflow".into()))?;
        if total_out > max_entry_bytes {
            return Err(Error::Limit(
                "ZIP member exceeds uncompressed ceiling".into(),
            ));
        }
        let slice = chunk
            .get(..n)
            .ok_or_else(|| Error::Integrity("invalid deflate read".into()))?;
        hasher.update(slice);
        out.try_reserve(slice.len())
            .map_err(|_| Error::Limit("ZIP output allocation".into()))?;
        out.extend_from_slice(slice);
    }
    Err(Error::Limit("ZIP deflate read step ceiling".into()))
}

struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
    total_bytes: u64,
}

impl<R> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            total_bytes: 0,
        }
    }

    fn finalize_digest(self) -> String {
        format!("{:x}", self.hasher.finalize())
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            let n_u64 = u64::try_from(n).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "file read length overflow")
            })?;
            let next = self.total_bytes.checked_add(n_u64).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "archive byte counter overflow",
                )
            })?;
            if next > MAX_BULK_ARCHIVE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("SEC bulk archive exceeds {MAX_BULK_ARCHIVE_BYTES} bytes"),
                ));
            }
            let slice = buf.get(..n).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid read length")
            })?;
            self.hasher.update(slice);
            self.total_bytes = next;
        }
        Ok(n)
    }
}

fn drain_hashing_reader<R: Read>(reader: &mut HashingReader<R>) -> Result<()> {
    let mut buf = [0_u8; IO_CHUNK_BYTES];
    for _ in 0..MAX_ARCHIVE_READ_STEPS {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
    }
    Err(Error::Limit(format!(
        "SEC bulk archive exceeds {MAX_BULK_ARCHIVE_BYTES} bytes"
    )))
}

struct BatchTx<'a> {
    conn: &'a Connection,
    active: bool,
    ops: usize,
}

impl<'a> BatchTx<'a> {
    const fn new(conn: &'a Connection) -> Self {
        Self {
            conn,
            active: false,
            ops: 0,
        }
    }

    fn ensure_active(&mut self) -> Result<()> {
        if !self.active {
            self.conn.execute_batch("BEGIN IMMEDIATE")?;
            self.active = true;
        }
        Ok(())
    }

    fn record_op(&mut self) -> Result<()> {
        self.ops = self.ops.saturating_add(1);
        if self.ops >= BULK_TX_BATCH_SIZE {
            self.conn.execute_batch("COMMIT")?;
            self.active = false;
            self.ops = 0;
        }
        Ok(())
    }

    fn finish(self, res: Result<()>) -> Result<()> {
        match res {
            Ok(()) if self.active => self.conn.execute_batch("COMMIT").map_err(Error::from),
            Ok(()) => Ok(()),
            Err(err) if self.active => match self.conn.execute_batch("ROLLBACK") {
                Ok(()) => Err(err),
                Err(rb_err) => Err(Error::Source(format!(
                    "{err}; SQLite rollback failed: {rb_err}"
                ))),
            },
            Err(err) => Err(err),
        }
    }
}

/// Normalized SQLite store for SEC bulk submissions, companyfacts, and watermarks.
pub struct SecBulkStore {
    connection: Connection,
}

impl SecBulkStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        verify_regular_or_missing(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
        let mut connection = Connection::open_with_flags(path, flags)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "cache_size", -131_072_i64)?;
        connection.pragma_update(None, "temp_store", "MEMORY")?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != 0 && version != BULK_DB_VERSION {
            return Err(Error::Invalid("unsupported SEC bulk DB version".into()));
        }
        tx.execute_batch(BULK_SCHEMA)?;
        if version == 0 {
            tx.pragma_update(None, "user_version", BULK_DB_VERSION)?;
        }
        tx.commit()?;
        Ok(Self { connection })
    }

    pub fn ingest_submissions_zip(
        &mut self,
        zip_path: &Path,
        as_of: &str,
        updated_at: &str,
        source_url: &str,
    ) -> Result<BulkIngestStats> {
        validate_date(as_of)?;
        validate_timestamp(updated_at)?;
        self.reject_watermark_regression(BulkFeed::Submissions, as_of)?;
        let mut reader =
            BufReader::with_capacity(ZIP_BUF_CAPACITY, HashingReader::new(File::open(zip_path)?));
        let mut stats = BulkIngestStats::default();
        let mut batch = BatchTx::new(&self.connection);
        let ctx = SubmissionIngestContext {
            as_of: Some(as_of),
            updated_at,
        };
        let res = stream_zip_members(&mut reader, |name, bytes| {
            ingest_submissions_member(&mut batch, &ctx, name, bytes, &mut stats)
        });
        batch.finish(res.map(|_| ()))?;
        let mut hashing = reader.into_inner();
        drain_hashing_reader(&mut hashing)?;
        let archive_sha256 = hashing.finalize_digest();
        stats.archive_sha256 = archive_sha256.clone();
        if stats.issuers_processed == 0 {
            return Err(Error::Source(
                "SEC submissions ZIP archive contained zero issuer records".into(),
            ));
        }
        self.set_watermark(&WatermarkUpdate {
            feed: BulkFeed::Submissions,
            last_date: as_of,
            source_url,
            archive_sha256: Some(&archive_sha256),
            updated_at,
        })?;
        Ok(stats)
    }

    pub fn ingest_companyfacts_zip(
        &mut self,
        zip_path: &Path,
        updated_at: &str,
        source_url: &str,
    ) -> Result<BulkIngestStats> {
        validate_timestamp(updated_at)?;
        let last_date = date_from_timestamp(updated_at)?;
        self.reject_watermark_regression(BulkFeed::CompanyFacts, &last_date)?;
        let mut reader =
            BufReader::with_capacity(ZIP_BUF_CAPACITY, HashingReader::new(File::open(zip_path)?));
        let mut stats = BulkIngestStats::default();
        let mut batch = BatchTx::new(&self.connection);
        let res = stream_zip_members(&mut reader, |name, bytes| {
            ingest_companyfacts_member(&mut batch, name, bytes, updated_at, &mut stats)
        });
        batch.finish(res.map(|_| ()))?;
        let mut hashing = reader.into_inner();
        drain_hashing_reader(&mut hashing)?;
        let archive_sha256 = hashing.finalize_digest();
        stats.archive_sha256 = archive_sha256.clone();
        if stats.issuers_processed == 0 {
            return Err(Error::Source(
                "SEC companyfacts ZIP archive contained zero issuer records".into(),
            ));
        }
        self.set_watermark(&WatermarkUpdate {
            feed: BulkFeed::CompanyFacts,
            last_date: &last_date,
            source_url,
            archive_sha256: Some(&archive_sha256),
            updated_at,
        })?;
        Ok(stats)
    }

    pub fn upsert_submissions_json(
        &mut self,
        cik: &str,
        bytes: &[u8],
        updated_at: &str,
    ) -> Result<usize> {
        let cik = normalize_cik(cik)?;
        validate_timestamp(updated_at)?;
        let payload = parse_submissions_payload(&cik, bytes, None)?;
        let entry = SubmissionsEntry::Primary(cik);
        let ctx = SubmissionIngestContext {
            as_of: None,
            updated_at,
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = persist_submissions(&tx, &entry, &ctx, &payload)?;
        tx.commit()?;
        Ok(count)
    }

    pub fn upsert_companyfacts_json(
        &mut self,
        cik: &str,
        bytes: &[u8],
        updated_at: &str,
    ) -> Result<usize> {
        let cik = normalize_cik(cik)?;
        validate_timestamp(updated_at)?;
        let payload = parse_companyfacts_payload(&cik, bytes)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = persist_companyfacts(&tx, &cik, updated_at, &payload)?;
        tx.commit()?;
        Ok(count)
    }

    pub fn issuer(&self, cik: &str) -> Result<Option<BulkIssuerRecord>> {
        let cik = normalize_cik(cik)?;
        let mut stmt = self.connection.prepare(
            "SELECT cik, entity_name, sic, sic_description, submissions_sha256, facts_sha256, updated_at
             FROM sec_bulk_issuers WHERE cik = ?1",
        )?;
        stmt.query_row(params![cik], |row| {
            Ok(BulkIssuerRecord {
                cik: row.get(0)?,
                entity_name: row.get(1)?,
                sic: row.get(2)?,
                sic_description: row.get(3)?,
                submissions_sha256: row.get(4)?,
                facts_sha256: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })
        .optional()
        .map_err(Error::from)
    }

    pub fn filings_for_cik(&self, cik: &str) -> Result<Vec<FilingEvidence>> {
        let cik = normalize_cik(cik)?;
        let limit = i64::try_from(MAX_FILINGS_PER_CIK.saturating_add(1))
            .map_err(|_| Error::Limit("filing query limit overflow".into()))?;
        let mut stmt = self.connection.prepare(
            "SELECT form, accession, filing_date, report_date, primary_document, items, amended_annual, non_reliance
             FROM sec_bulk_filings WHERE cik = ?1 ORDER BY filing_date ASC, accession ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![cik, limit], decode_filing_sql_row)?;
        let mut out = Vec::new();
        for item in rows {
            if out.len() >= MAX_FILINGS_PER_CIK {
                return Err(Error::Limit(
                    "CIK filing count exceeds query ceiling".into(),
                ));
            }
            let filing = item?;
            out.try_reserve(1)
                .map_err(|_| Error::Limit("CIK filing allocation failed".into()))?;
            out.push(filing);
        }
        Ok(out)
    }

    pub fn facts_for_cik(&self, cik: &str, concept: &str) -> Result<Vec<BulkFactRow>> {
        let cik = normalize_cik(cik)?;
        let limit = i64::try_from(MAX_FACTS_PER_CIK.saturating_add(1))
            .map_err(|_| Error::Limit("fact query limit overflow".into()))?;
        let mut stmt = self.connection.prepare(
            "SELECT cik, taxonomy, concept, unit, row_index, accession, filed, end_date, start_date, form, fp, fy, val
             FROM sec_bulk_facts WHERE cik = ?1 AND concept = ?2
             ORDER BY taxonomy ASC, unit ASC, end_date ASC, filed ASC, row_index ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![cik, concept, limit], decode_fact_sql_row)?;
        let mut out = Vec::new();
        for item in rows {
            if out.len() >= MAX_FACTS_PER_CIK {
                return Err(Error::Limit("CIK fact count exceeds query ceiling".into()));
            }
            let fact = map_fact_sql_row(item?)?;
            out.try_reserve(1)
                .map_err(|_| Error::Limit("CIK fact allocation failed".into()))?;
            out.push(fact);
        }
        Ok(out)
    }

    pub fn watermark(&self, feed: BulkFeed) -> Result<Option<BulkWatermark>> {
        let mut stmt = self.connection.prepare(
            "SELECT feed, last_date, source_url, archive_sha256, updated_at
             FROM sec_bulk_watermarks WHERE feed = ?1",
        )?;
        stmt.query_row(params![feed.as_str()], |row| {
            Ok(BulkWatermark {
                feed: row.get(0)?,
                last_date: row.get(1)?,
                source_url: row.get(2)?,
                archive_sha256: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })
        .optional()
        .map_err(Error::from)
    }

    fn reject_watermark_regression(&self, feed: BulkFeed, last_date: &str) -> Result<()> {
        match self.watermark(feed)? {
            Some(existing) if last_date < existing.last_date.as_str() => {
                Err(Error::Integrity(format!(
                    "SEC bulk watermark regression for {}: {last_date} < {}",
                    feed.as_str(),
                    existing.last_date,
                )))
            }
            _ => Ok(()),
        }
    }

    pub fn set_watermark(&mut self, update: &WatermarkUpdate<'_>) -> Result<()> {
        if update.source_url.trim().is_empty() {
            return Err(Error::Invalid("watermark source_url required".into()));
        }
        validate_date(update.last_date)?;
        validate_timestamp(update.updated_at)?;
        if let Some(hash) = update.archive_sha256 {
            validate_hash(hash)?;
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT last_date FROM sec_bulk_watermarks WHERE feed = ?1",
                params![update.feed.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing_date) = existing
            && update.last_date < existing_date.as_str()
        {
            return Err(Error::Integrity(format!(
                "SEC bulk watermark regression for {}: {} < {existing_date}",
                update.feed.as_str(),
                update.last_date,
            )));
        }
        tx.execute(
            "INSERT INTO sec_bulk_watermarks (feed, last_date, source_url, archive_sha256, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(feed) DO UPDATE SET last_date = excluded.last_date, source_url = excluded.source_url,
                 archive_sha256 = excluded.archive_sha256, updated_at = excluded.updated_at",
            params![
                update.feed.as_str(),
                update.last_date,
                update.source_url,
                update.archive_sha256,
                update.updated_at,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn issuer_count(&self) -> Result<usize> {
        let count: i64 =
            self.connection
                .query_row("SELECT COUNT(*) FROM sec_bulk_issuers", [], |r| r.get(0))?;
        usize::try_from(count).map_err(|_| Error::Integrity("negative issuer count".into()))
    }

    /// Loads per-CIK SIC codes and SEC filer types (`10-K` vs `20-F`/`40-F`) from
    /// bulk submissions tables for deterministic full-US universe filtering.
    pub fn load_cik_metadata(
        &self,
    ) -> Result<std::collections::BTreeMap<String, super::us_universe::CikMetadata>> {
        let mut metadata = std::collections::BTreeMap::new();
        {
            let mut stmt = self
                .connection
                .prepare("SELECT cik, sic FROM sec_bulk_issuers ORDER BY cik ASC")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if metadata.len() >= MAX_ZIP_MEMBERS {
                    return Err(Error::Limit(format!(
                        "bulk CIK metadata exceeds {MAX_ZIP_MEMBERS} issuers"
                    )));
                }
                let cik: String = row.get(0)?;
                let sic_text: Option<String> = row.get(1)?;
                let sic_code = sic_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| {
                        (s.len() == 3 || s.len() == 4) && s.bytes().all(|b| b.is_ascii_digit())
                    })
                    .and_then(|s| s.parse::<u32>().ok());
                metadata.insert(
                    cik,
                    super::us_universe::CikMetadata {
                        sic_code,
                        filer_type: crate::model::SecFilerType::Unknown,
                    },
                );
            }
        }
        {
            let mut stmt = self.connection.prepare(
                "SELECT cik, form FROM sec_bulk_filings
                 WHERE form IN ('10-K', '10-K/A', '10-KT', '10-KT/A', '20-F', '20-F/A', '40-F', '40-F/A')
                 ORDER BY cik ASC, COALESCE(report_date, '') DESC, filing_date DESC, accession DESC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let cik: String = row.get(0)?;
                let form: String = row.get(1)?;
                if let Some(entry) = metadata.get_mut(&cik)
                    && entry.filer_type == crate::model::SecFilerType::Unknown
                {
                    entry.filer_type = match form.trim() {
                        "10-K" | "10-K/A" | "10-KT" | "10-KT/A" => {
                            crate::model::SecFilerType::Domestic10K
                        }
                        "40-F" | "40-F/A" => crate::model::SecFilerType::Canadian40F,
                        "20-F" | "20-F/A" => crate::model::SecFilerType::Foreign20F,
                        _ => crate::model::SecFilerType::Unknown,
                    };
                }
            }
        }
        Ok(metadata)
    }

    pub fn reconstruct_companyfacts_payload(
        &self,
        cik: &str,
        issuer_id: &str,
        retrieved_at: &str,
    ) -> Result<Option<crate::model::RawPayload>> {
        let cik = normalize_cik(cik)?;
        let Some(issuer) = self.issuer(&cik)? else {
            return Ok(None);
        };
        if issuer.facts_sha256.is_none() {
            return Ok(None);
        }
        let limit = i64::try_from(MAX_FACTS_PER_CIK.saturating_add(1))
            .map_err(|_| Error::Limit("bulk fact query limit overflow".into()))?;
        let mut stmt = self.connection.prepare_cached(
            "SELECT taxonomy, concept, unit, accession, filed, end_date, start_date, form, fp, fy, val
             FROM sec_bulk_facts WHERE cik = ?1
             ORDER BY taxonomy ASC, concept ASC, unit ASC, row_index ASC
             LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![cik, limit])?;
        let mut taxonomies = Map::<String, Value>::new();
        let mut count = 0_usize;
        while let Some(row) = rows.next()? {
            if count >= MAX_FACTS_PER_CIK {
                return Err(Error::Limit("CIK fact count exceeds query ceiling".into()));
            }
            count = count.saturating_add(1);
            let taxonomy: String = row.get(0)?;
            let concept: String = row.get(1)?;
            let unit: String = row.get(2)?;
            let accession: String = row.get(3)?;
            let filed: String = row.get(4)?;
            let end_date: String = row.get(5)?;
            let start_date: Option<String> = row.get(6)?;
            let form: String = row.get(7)?;
            let fp: Option<String> = row.get(8)?;
            let fy: Option<i64> = row.get(9)?;
            let val_text: String = row.get(10)?;
            let val_num = val_text
                .parse::<serde_json::Number>()
                .map_err(|_| Error::Integrity(format!("corrupt bulk fact number {val_text}")))?;
            let mut fact_obj = Map::new();
            fact_obj.insert("accn".into(), Value::String(accession));
            fact_obj.insert("filed".into(), Value::String(filed));
            fact_obj.insert("end".into(), Value::String(end_date));
            if let Some(start) = start_date {
                fact_obj.insert("start".into(), Value::String(start));
            }
            fact_obj.insert("form".into(), Value::String(form));
            if let Some(fp_val) = fp {
                fact_obj.insert("fp".into(), Value::String(fp_val));
            }
            if let Some(fy_val) = fy {
                fact_obj.insert("fy".into(), Value::Number(serde_json::Number::from(fy_val)));
            }
            fact_obj.insert("val".into(), Value::Number(val_num));

            let tax_map = taxonomies
                .entry(taxonomy)
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or_else(|| Error::Integrity("taxonomy map corruption".into()))?;
            let concept_obj = tax_map
                .entry(concept)
                .or_insert_with(|| {
                    let mut m = Map::new();
                    m.insert("units".into(), Value::Object(Map::new()));
                    Value::Object(m)
                })
                .as_object_mut()
                .ok_or_else(|| Error::Integrity("concept map corruption".into()))?;
            let units_map = concept_obj
                .entry("units".to_owned())
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or_else(|| Error::Integrity("units map corruption".into()))?;
            let unit_arr = units_map
                .entry(unit)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| Error::Integrity("unit array corruption".into()))?;
            unit_arr.push(Value::Object(fact_obj));
        }
        let mut root = Map::new();
        root.insert("cik".into(), Value::String(cik.clone()));
        root.insert("entityName".into(), Value::String(issuer.entity_name));
        root.insert("facts".into(), Value::Object(taxonomies));
        let bytes = serde_json::to_vec(&Value::Object(root))?;
        let payload = crate::model::RawPayload::new(
            &format!("sec_bulk/companyfacts/CIK{cik}.json"),
            crate::model::Dataset::SecCompanyFacts,
            Some(issuer_id.into()),
            retrieved_at,
            bytes,
        )?;
        Ok(Some(payload))
    }
}

fn verify_regular_or_missing(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(Error::Integrity(
            "bulk DB path is not a regular file".into(),
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::Io(err)),
    }
}

fn decode_filing_sql_row(row: &Row<'_>) -> rusqlite::Result<FilingEvidence> {
    Ok(FilingEvidence {
        form: row.get(0)?,
        accession: row.get(1)?,
        filing_date: row.get(2)?,
        report_date: row.get(3)?,
        primary_document: row.get(4)?,
        items: row.get(5)?,
        amended_annual: row.get::<_, i64>(6)? != 0,
        non_reliance: row.get::<_, i64>(7)? != 0,
    })
}

fn decode_fact_sql_row(row: &Row<'_>) -> rusqlite::Result<(BulkFactRow, i64, Option<i64>)> {
    Ok((
        BulkFactRow {
            cik: row.get(0)?,
            taxonomy: row.get(1)?,
            concept: row.get(2)?,
            unit: row.get(3)?,
            row_index: 0,
            accession: row.get(5)?,
            filed: row.get(6)?,
            end_date: row.get(7)?,
            start_date: row.get(8)?,
            form: row.get(9)?,
            fp: row.get(10)?,
            fy: None,
            val: row.get(12)?,
        },
        row.get::<_, i64>(4)?,
        row.get::<_, Option<i64>>(11)?,
    ))
}

fn map_fact_sql_row(
    (mut fact, idx, raw_fy): (BulkFactRow, i64, Option<i64>),
) -> Result<BulkFactRow> {
    fact.row_index =
        usize::try_from(idx).map_err(|_| Error::Integrity("negative row_index".into()))?;
    fact.fy = raw_fy
        .map(|y| i32::try_from(y).map_err(|_| Error::Integrity("fy out of range".into())))
        .transpose()?;
    Ok(fact)
}

fn ingest_submissions_member(
    batch: &mut BatchTx<'_>,
    ctx: &SubmissionIngestContext<'_>,
    name: &str,
    bytes: &[u8],
    stats: &mut BulkIngestStats,
) -> Result<()> {
    let Some(entry) = classify_submissions_entry(name) else {
        stats.skipped_entries = stats.skipped_entries.saturating_add(1);
        return Ok(());
    };
    if is_empty_json_object(bytes) {
        stats.skipped_entries = stats.skipped_entries.saturating_add(1);
        return Ok(());
    }
    let payload = parse_submissions_payload(entry.cik(), bytes, ctx.as_of)?;
    batch.ensure_active()?;
    let inserted = persist_submissions(batch.conn, &entry, ctx, &payload)?;
    if entry.is_primary() {
        stats.issuers_processed = stats.issuers_processed.saturating_add(1);
    }
    stats.filings_upserted = stats.filings_upserted.saturating_add(inserted);
    batch.record_op()
}

fn ingest_companyfacts_member(
    batch: &mut BatchTx<'_>,
    name: &str,
    bytes: &[u8],
    updated_at: &str,
    stats: &mut BulkIngestStats,
) -> Result<()> {
    let Some(cik) = parse_cik_json_filename(name) else {
        stats.skipped_entries = stats.skipped_entries.saturating_add(1);
        return Ok(());
    };
    if is_empty_json_object(bytes) {
        stats.skipped_entries = stats.skipped_entries.saturating_add(1);
        return Ok(());
    }
    let payload = parse_companyfacts_payload(&cik, bytes)?;
    batch.ensure_active()?;
    let inserted = persist_companyfacts(batch.conn, &cik, updated_at, &payload)?;
    stats.issuers_processed = stats.issuers_processed.saturating_add(1);
    stats.facts_upserted = stats.facts_upserted.saturating_add(inserted);
    batch.record_op()
}

fn is_empty_json_object(bytes: &[u8]) -> bool {
    let trimmed = bytes.trim_ascii();
    trimmed.is_empty()
        || trimmed
            .strip_prefix(b"{")
            .and_then(|rest| rest.strip_suffix(b"}"))
            .is_some_and(|inner| inner.trim_ascii().is_empty())
}

enum SubmissionsEntry {
    Primary(String),
    History(String),
}

impl SubmissionsEntry {
    fn cik(&self) -> &str {
        match self {
            Self::Primary(cik) | Self::History(cik) => cik,
        }
    }

    const fn is_primary(&self) -> bool {
        matches!(self, Self::Primary(_))
    }
}

struct SubmissionIngestContext<'a> {
    as_of: Option<&'a str>,
    updated_at: &'a str,
}

struct ParsedFilingRow {
    accession: String,
    form: String,
    filing_date: String,
    report_date: Option<String>,
    primary_document: String,
    items: Option<String>,
    amended_annual: bool,
    non_reliance: bool,
}

struct ParsedSubmissionsPayload {
    entity_name: String,
    sic: Option<String>,
    sic_description: Option<String>,
    payload_sha256: String,
    filings: Vec<ParsedFilingRow>,
}

struct SubmissionColumns<'a> {
    forms: &'a [Value],
    accessions: &'a [Value],
    dates: &'a [Value],
    documents: &'a [Value],
    report_dates: Option<&'a Vec<Value>>,
    items_col: Option<&'a Vec<Value>>,
}

struct ParsedFactRow {
    taxonomy: &'static str,
    concept: String,
    unit: String,
    row_index: i64,
    accession: String,
    filed: String,
    end_date: String,
    start_date: Option<String>,
    form: String,
    fp: Option<String>,
    fy: Option<i32>,
    val: String,
}

struct ParsedCompanyFactsPayload {
    entity_name: String,
    payload_sha256: String,
    facts: Vec<ParsedFactRow>,
}

#[derive(Clone, Copy)]
struct FactSeriesKey<'a> {
    taxonomy: &'static str,
    concept: &'a str,
    unit: &'a str,
}

fn classify_submissions_entry(name: &str) -> Option<SubmissionsEntry> {
    if let Some(cik) = parse_cik_json_filename(name) {
        return Some(SubmissionsEntry::Primary(cik));
    }
    let (cik_raw, suffix) = name
        .strip_prefix("CIK")?
        .strip_suffix(".json")?
        .split_once("-submissions-")?;
    (cik_raw.len() == 10
        && cik_raw.bytes().all(|b| b.is_ascii_digit())
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit()))
    .then(|| normalize_cik(cik_raw).ok().map(SubmissionsEntry::History))
    .flatten()
}

fn parse_cik_json_filename(name: &str) -> Option<String> {
    let raw = name.strip_prefix("CIK")?.strip_suffix(".json")?;
    (raw.len() == 10 && raw.bytes().all(|b| b.is_ascii_digit()))
        .then(|| normalize_cik(raw).ok())
        .flatten()
}

fn parse_submissions_payload(
    cik: &str,
    bytes: &[u8],
    as_of: Option<&str>,
) -> Result<ParsedSubmissionsPayload> {
    let value: Value = serde_json::from_slice(bytes)?;
    if let Some(json_cik) = value.get("cik")
        && parse_json_cik(Some(json_cik)).as_deref() != Some(cik)
    {
        return Err(Error::Source("SEC bulk submissions CIK mismatch".into()));
    }
    let entity_name = clean_text_or_empty(value.get("name"), 256)?;
    let sic = parse_sic(value.get("sic"));
    let sic_description = optional_clean_text(value.get("sicDescription"), 256)?;
    let recent = match value.get("filings").and_then(|f| f.get("recent")) {
        Some(node) => node,
        None => &value,
    };
    let filings = parse_submission_filings(recent, as_of)?;
    Ok(ParsedSubmissionsPayload {
        entity_name,
        sic,
        sic_description,
        payload_sha256: sha256(bytes),
        filings,
    })
}

fn parse_submission_filings(recent: &Value, as_of: Option<&str>) -> Result<Vec<ParsedFilingRow>> {
    let cols = extract_submission_columns(recent)?;
    let mut out = Vec::new();
    for idx in 0..cols.forms.len() {
        if let Some(row) = parse_single_filing(&cols, idx, as_of)? {
            out.try_reserve(1)
                .map_err(|_| Error::Limit("SEC submissions filing allocation failed".into()))?;
            out.push(row);
        }
    }
    Ok(out)
}

fn extract_submission_columns(recent: &Value) -> Result<SubmissionColumns<'_>> {
    let forms = json_column(recent, "form")?;
    let accessions = json_column(recent, "accessionNumber")?;
    let dates = json_column(recent, "filingDate")?;
    let documents = json_column(recent, "primaryDocument")?;
    if forms.len() != accessions.len()
        || forms.len() != dates.len()
        || forms.len() != documents.len()
    {
        return Err(Error::Source(
            "SEC submissions column length mismatch".into(),
        ));
    }
    let report_dates = recent.get("reportDate").and_then(Value::as_array);
    let items_col = recent.get("items").and_then(Value::as_array);
    if report_dates.is_some_and(|c| c.len() != forms.len())
        || items_col.is_some_and(|c| c.len() != forms.len())
    {
        return Err(Error::Source(
            "SEC submissions optional column mismatch".into(),
        ));
    }
    Ok(SubmissionColumns {
        forms,
        accessions,
        dates,
        documents,
        report_dates,
        items_col,
    })
}

fn parse_single_filing(
    cols: &SubmissionColumns<'_>,
    idx: usize,
    as_of: Option<&str>,
) -> Result<Option<ParsedFilingRow>> {
    let (Some(form_val), Some(acc_val), Some(date_val), Some(doc_val)) = (
        cols.forms.get(idx),
        cols.accessions.get(idx),
        cols.dates.get(idx),
        cols.documents.get(idx),
    ) else {
        return Err(Error::Source(
            "SEC submissions column length mismatch".into(),
        ));
    };
    let form = required_clean_str(form_val, 64, "form")?;
    let filing_date = required_clean_str(date_val, 16, "filingDate")?;
    validate_date(&filing_date)?;
    if as_of.is_some_and(|cutoff| filing_date.as_str() > cutoff) {
        return Ok(None);
    }
    let items = cols
        .items_col
        .and_then(|col| col.get(idx))
        .map(parse_items_value)
        .transpose()?
        .flatten();
    let is_8k = matches!(form.as_str(), "8-K" | "8-K/A");
    let non_reliance = is_8k && items_contains(items.as_deref(), &["4.02"]);
    let retain_8k = is_8k && items_contains(items.as_deref(), &["4.02", "2.01", "2.05"]);
    if !(is_retained_submission_form(&form) || retain_8k) {
        return Ok(None);
    }
    let accession = required_clean_str(acc_val, 32, "accessionNumber")?;
    validate_accession(&accession)?;
    let primary_document = clean_primary_document(doc_val)?;
    let report_date = parse_optional_report_date(cols.report_dates, idx)?;
    let amended_annual = matches!(form.as_str(), "10-K/A" | "10-KT/A" | "20-F/A" | "40-F/A");
    Ok(Some(ParsedFilingRow {
        accession,
        form,
        filing_date,
        report_date,
        primary_document,
        items,
        amended_annual,
        non_reliance,
    }))
}

fn clean_primary_document(doc_val: &Value) -> Result<String> {
    let primary_document = clean_text_or_empty(Some(doc_val), 256)?;
    if primary_document.is_empty() {
        return Ok(primary_document);
    }
    if primary_document.starts_with('/')
        || primary_document.ends_with('/')
        || primary_document.contains('\\')
    {
        return Err(Error::Source("unsafe SEC primaryDocument path".into()));
    }
    let mut count = 0_usize;
    for segment in primary_document.split('/') {
        count = count.saturating_add(1);
        if segment.is_empty() || segment == "." || segment == ".." || count > 2 {
            return Err(Error::Source("unsafe SEC primaryDocument path".into()));
        }
    }
    Ok(primary_document)
}

fn parse_optional_report_date(
    report_dates: Option<&Vec<Value>>,
    idx: usize,
) -> Result<Option<String>> {
    let report_date = report_dates
        .and_then(|col| col.get(idx))
        .map(|val| optional_clean_text(Some(val), 16))
        .transpose()?
        .flatten();
    if let Some(ref rd) = report_date {
        validate_date(rd)?;
    }
    Ok(report_date)
}

fn persist_submissions(
    conn: &Connection,
    entry: &SubmissionsEntry,
    ctx: &SubmissionIngestContext<'_>,
    payload: &ParsedSubmissionsPayload,
) -> Result<usize> {
    upsert_submission_issuer(conn, entry, ctx, payload)?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO sec_bulk_filings (cik, accession, form, filing_date, report_date, primary_document, items, amended_annual, non_reliance)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(cik, accession) DO UPDATE SET form = excluded.form, filing_date = excluded.filing_date,
            report_date = excluded.report_date, primary_document = excluded.primary_document, items = excluded.items,
            amended_annual = excluded.amended_annual, non_reliance = excluded.non_reliance",
    )?;
    let cik = entry.cik();
    for row in &payload.filings {
        stmt.execute(params![
            cik,
            row.accession,
            row.form,
            row.filing_date,
            row.report_date,
            row.primary_document,
            row.items,
            i64::from(row.amended_annual),
            i64::from(row.non_reliance),
        ])?;
    }
    Ok(payload.filings.len())
}

fn upsert_submission_issuer(
    conn: &Connection,
    entry: &SubmissionsEntry,
    ctx: &SubmissionIngestContext<'_>,
    payload: &ParsedSubmissionsPayload,
) -> Result<()> {
    let cik = entry.cik();
    if entry.is_primary() {
        conn.execute(
            "INSERT INTO sec_bulk_issuers (cik, entity_name, sic, sic_description, submissions_sha256, facts_sha256, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)
             ON CONFLICT(cik) DO UPDATE SET entity_name = excluded.entity_name, sic = excluded.sic,
                sic_description = excluded.sic_description, submissions_sha256 = excluded.submissions_sha256,
                updated_at = excluded.updated_at",
            params![
                cik,
                payload.entity_name,
                payload.sic,
                payload.sic_description,
                payload.payload_sha256,
                ctx.updated_at,
            ],
        )?;
    } else {
        conn.execute(
            "INSERT INTO sec_bulk_issuers (cik, entity_name, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT(cik) DO NOTHING",
            params![cik, payload.entity_name, ctx.updated_at],
        )?;
    }
    Ok(())
}

fn is_retained_submission_form(form: &str) -> bool {
    matches!(
        form,
        "10-K"
            | "10-K/A"
            | "10-KT"
            | "10-KT/A"
            | "20-F"
            | "20-F/A"
            | "40-F"
            | "40-F/A"
            | "10-Q"
            | "10-Q/A"
            | "10-QT"
            | "10-QT/A"
            | "10"
            | "DEF 14A"
    ) || form.starts_with("10-12B")
        || form.starts_with("10-12G")
}

fn items_contains(items: Option<&str>, targets: &[&str]) -> bool {
    items.is_some_and(|raw| {
        raw.split(',')
            .map(str::trim)
            .any(|item| targets.contains(&item))
    })
}

fn parse_items_value(value: &Value) -> Result<Option<String>> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            if text.len() > 256 || text.chars().any(char::is_control) {
                return Err(Error::Source("SEC items field exceeds bounds".into()));
            }
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Value::Array(arr) => {
            let mut joined = Vec::new();
            for item in arr.iter().take(64) {
                if let Some(s) = item.as_str() {
                    if s.len() > 32 || s.chars().any(char::is_control) {
                        return Err(Error::Source("SEC items element exceeds bounds".into()));
                    }
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        joined
                            .try_reserve(1)
                            .map_err(|_| Error::Limit("SEC items allocation failed".into()))?;
                        joined.push(trimmed);
                    }
                }
            }
            Ok((!joined.is_empty()).then(|| joined.join(",")))
        }
        _ => Err(Error::Source("SEC items column has invalid type".into())),
    }
}

fn parse_companyfacts_payload(cik: &str, bytes: &[u8]) -> Result<ParsedCompanyFactsPayload> {
    let value: Value = serde_json::from_slice(bytes)?;
    if let Some(json_cik) = value.get("cik")
        && parse_json_cik(Some(json_cik)).as_deref() != Some(cik)
    {
        return Err(Error::Source(
            "SEC companyfacts CIK does not match entry".into(),
        ));
    }
    let entity_name = clean_text_or_empty(value.get("entityName"), 256)?;
    let facts_obj = value
        .get("facts")
        .and_then(Value::as_object)
        .ok_or_else(|| Error::Source("SEC companyfacts missing facts object".into()))?;
    let mut facts = Vec::new();
    for taxonomy in ["us-gaap", "dei", "ifrs-full"] {
        if let Some(concepts) = facts_obj.get(taxonomy).and_then(Value::as_object) {
            parse_taxonomy_facts(taxonomy, concepts, &mut facts)?;
        }
    }
    Ok(ParsedCompanyFactsPayload {
        entity_name,
        payload_sha256: sha256(bytes),
        facts,
    })
}

fn parse_taxonomy_facts(
    taxonomy: &'static str,
    concepts: &Map<String, Value>,
    out: &mut Vec<ParsedFactRow>,
) -> Result<()> {
    if concepts.len() > MAX_CONCEPTS_PER_TAXONOMY {
        return Err(Error::Limit("SEC companyfacts concept ceiling".into()));
    }
    for (concept, concept_obj) in concepts {
        if concept.is_empty() || concept.len() > 256 || concept.chars().any(char::is_control) {
            return Err(Error::Source("invalid SEC concept name".into()));
        }
        let Some(units) = concept_obj.get("units").and_then(Value::as_object) else {
            continue;
        };
        if units.len() > MAX_UNITS_PER_CONCEPT {
            return Err(Error::Limit("SEC companyfacts unit ceiling".into()));
        }
        for (unit, rows_val) in units {
            if unit.is_empty() || unit.len() > 64 || unit.chars().any(char::is_control) {
                return Err(Error::Source("invalid SEC unit name".into()));
            }
            if let Some(rows) = rows_val.as_array() {
                let key = FactSeriesKey {
                    taxonomy,
                    concept,
                    unit,
                };
                parse_unit_facts(key, rows, out)?;
            }
        }
    }
    Ok(())
}

fn parse_unit_facts(
    key: FactSeriesKey<'_>,
    rows: &[Value],
    out: &mut Vec<ParsedFactRow>,
) -> Result<()> {
    if rows.len() > MAX_FACT_ROWS_PER_UNIT {
        return Err(Error::Limit("SEC companyfacts unit row ceiling".into()));
    }
    for (row_index, row) in rows.iter().enumerate() {
        if out.len() >= MAX_FACTS_PER_CIK {
            return Err(Error::Limit("SEC companyfacts total row ceiling".into()));
        }
        let parsed = parse_single_fact_row(key, row_index, row)?;
        out.try_reserve(1)
            .map_err(|_| Error::Limit("SEC companyfacts row allocation failed".into()))?;
        out.push(parsed);
    }
    Ok(())
}

fn required_fact_field(row: &Value, key: &str, max_len: usize) -> Result<String> {
    let val = row
        .get(key)
        .ok_or_else(|| Error::Source(format!("SEC fact missing {key}")))?;
    required_clean_str(val, max_len, key)
}

fn parse_single_fact_row(
    key: FactSeriesKey<'_>,
    row_index: usize,
    row: &Value,
) -> Result<ParsedFactRow> {
    let accession = required_fact_field(row, "accn", 32)?;
    validate_accession(&accession)?;
    let filed = required_fact_field(row, "filed", 16)?;
    validate_date(&filed)?;
    let end_date = required_fact_field(row, "end", 16)?;
    validate_date(&end_date)?;
    let start_date = optional_clean_text(row.get("start"), 16)?;
    if let Some(ref start) = start_date {
        validate_date(start)?;
    }
    let form = required_fact_field(row, "form", 64)?;
    let fp = optional_clean_text(row.get("fp"), 16)?;
    let fy = parse_optional_fy(row.get("fy"))?;
    let val = parse_fact_decimal(
        row.get("val")
            .ok_or_else(|| Error::Source("SEC fact missing val".into()))?,
    )?;
    let row_idx_i64 =
        i64::try_from(row_index).map_err(|_| Error::Limit("row_index overflow".into()))?;
    Ok(ParsedFactRow {
        taxonomy: key.taxonomy,
        concept: key.concept.to_owned(),
        unit: key.unit.to_owned(),
        row_index: row_idx_i64,
        accession,
        filed,
        end_date,
        start_date,
        form,
        fp,
        fy,
        val,
    })
}

fn persist_companyfacts(
    conn: &Connection,
    cik: &str,
    updated_at: &str,
    payload: &ParsedCompanyFactsPayload,
) -> Result<usize> {
    conn.execute(
        "INSERT INTO sec_bulk_issuers (cik, entity_name, sic, sic_description, submissions_sha256, facts_sha256, updated_at)
         VALUES (?1, ?2, NULL, NULL, NULL, ?3, ?4)
         ON CONFLICT(cik) DO UPDATE SET
            entity_name = CASE WHEN sec_bulk_issuers.entity_name = '' THEN excluded.entity_name ELSE sec_bulk_issuers.entity_name END,
            facts_sha256 = excluded.facts_sha256, updated_at = excluded.updated_at",
        params![cik, payload.entity_name, payload.payload_sha256, updated_at],
    )?;
    conn.execute("DELETE FROM sec_bulk_facts WHERE cik = ?1", params![cik])?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO sec_bulk_facts (cik, taxonomy, concept, unit, row_index, accession, filed, end_date, start_date, form, fp, fy, val)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?;
    for row in &payload.facts {
        stmt.execute(params![
            cik,
            row.taxonomy,
            row.concept,
            row.unit,
            row.row_index,
            row.accession,
            row.filed,
            row.end_date,
            row.start_date,
            row.form,
            row.fp,
            row.fy,
            row.val,
        ])?;
    }
    Ok(payload.facts.len())
}

/// Streams a bulk SEC ZIP archive over HTTPS directly into a `.tmp` file,
/// enforces `MAX_BULK_ARCHIVE_BYTES`, computes SHA-256 on the fly, and atomically
/// renames into `dest_path`.
pub fn download_sec_archive_to_file(
    url: &str,
    dest_path: &Path,
    sec_user_agent: &str,
) -> Result<DownloadedArchive> {
    if !(url.starts_with("https://www.sec.gov/") || url.starts_with("https://data.sec.gov/"))
        || url.len() > 512
        || url.chars().any(char::is_control)
    {
        return Err(Error::Invalid("invalid SEC bulk archive URL".into()));
    }
    let ua = sec_user_agent.trim();
    if ua.is_empty() || ua.len() > 256 || ua.chars().any(char::is_control) {
        return Err(Error::Invalid("invalid SEC User-Agent".into()));
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .https_only(true)
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_global(Some(Duration::from_secs(1800)))
        .build()
        .into();

    let mut response = agent
        .get(url)
        .header("User-Agent", ua)
        .header("Accept", "application/zip, application/octet-stream")
        .header("Accept-Encoding", "identity")
        .call()
        .map_err(|err| Error::Source(format!("SEC bulk archive request failed: {err}")))?;

    let status = response.status().as_u16();
    if status != 200 {
        return Err(Error::Source(format!(
            "SEC bulk archive HTTP {status} for {url}"
        )));
    }
    stream_reader_to_file(
        response.body_mut().as_reader(),
        dest_path,
        MAX_BULK_ARCHIVE_BYTES,
    )
}

fn stream_reader_to_file(
    mut reader: impl Read,
    dest_path: &Path,
    max_bytes: u64,
) -> Result<DownloadedArchive> {
    if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = unique_tmp_path(dest_path)?;
    let (bytes, digest) = match write_hashed_temp_file(&mut reader, &tmp_path, max_bytes) {
        Ok(res) => res,
        Err(err) => return Err(cleanup_temp_file(&tmp_path, err)),
    };
    if let Err(err) = fs::rename(&tmp_path, dest_path) {
        return Err(cleanup_temp_file(&tmp_path, Error::Io(err)));
    }
    if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let dir = File::open(parent)?;
        dir.sync_all()?;
    }
    Ok(DownloadedArchive {
        path: dest_path.to_owned(),
        bytes,
        sha256: digest,
    })
}

fn write_hashed_temp_file(
    reader: &mut impl Read,
    tmp_path: &Path,
    max_bytes: u64,
) -> Result<(u64, String)> {
    if max_bytes > MAX_BULK_ARCHIVE_BYTES {
        return Err(Error::Limit(
            "SEC bulk archive limit exceeds ceiling".into(),
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp_path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; IO_CHUNK_BYTES];
    let mut total = 0_u64;
    for _ in 0..MAX_ARCHIVE_READ_STEPS {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            file.flush()?;
            file.sync_all()?;
            return Ok((total, format!("{:x}", hasher.finalize())));
        }
        let n_u64 = u64::try_from(n).map_err(|_| Error::Limit("download chunk".into()))?;
        let next = total
            .checked_add(n_u64)
            .ok_or_else(|| Error::Limit("byte overflow".into()))?;
        if next > max_bytes {
            return Err(Error::Limit(format!(
                "SEC bulk archive exceeds {max_bytes} bytes"
            )));
        }
        let slice = buf
            .get(..n)
            .ok_or_else(|| Error::Integrity("invalid download chunk".into()))?;
        hasher.update(slice);
        file.write_all(slice)?;
        total = next;
    }
    Err(Error::Limit("SEC bulk archive read step ceiling".into()))
}

fn cleanup_temp_file(tmp_path: &Path, primary: Error) -> Error {
    match fs::remove_file(tmp_path) {
        Ok(()) => primary,
        Err(rm_err) if rm_err.kind() == std::io::ErrorKind::NotFound => primary,
        Err(rm_err) => Error::Io(std::io::Error::new(
            rm_err.kind(),
            format!(
                "{primary}; cleanup of {} failed: {rm_err}",
                tmp_path.display()
            ),
        )),
    }
}

fn unique_tmp_path(dest_path: &Path) -> Result<PathBuf> {
    let parent = match dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p,
        None => Path::new("."),
    };
    let file_name = dest_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::Invalid("invalid destination archive filename".into()))?;
    let seq = TMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!("{file_name}.tmp.{}.{seq}", std::process::id())))
}

/// Computes the SEC daily index relative endpoint for `YYYY-MM-DD`.
pub fn daily_index_endpoint(date: &str, feed: DailyIndexFeed) -> Result<String> {
    validate_date(date)?;
    let fmt = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
        .map_err(|_| Error::Invalid("date format".into()))?;
    let parsed = time::Date::parse(date, &fmt)
        .map_err(|_| Error::Invalid(format!("invalid date: {date}")))?;
    let (quarter, month_num) = match parsed.month() {
        time::Month::January => (1_u8, 1_u8),
        time::Month::February => (1, 2),
        time::Month::March => (1, 3),
        time::Month::April => (2, 4),
        time::Month::May => (2, 5),
        time::Month::June => (2, 6),
        time::Month::July => (3, 7),
        time::Month::August => (3, 8),
        time::Month::September => (3, 9),
        time::Month::October => (4, 10),
        time::Month::November => (4, 11),
        time::Month::December => (4, 12),
    };
    let prefix = feed.prefix();
    Ok(format!(
        "Archives/edgar/daily-index/{}/QTR{quarter}/{prefix}.{:04}{month_num:02}{:02}.idx",
        parsed.year(),
        parsed.year(),
        parsed.day(),
    ))
}

pub(super) fn daily_index_request(date: &str, feed: DailyIndexFeed) -> Result<Request> {
    Ok(Request {
        dataset: Dataset::SecDailyIndex,
        subject: Some(date.to_owned()),
        service: Service::Sec,
        endpoint: daily_index_endpoint(date, feed)?,
        query: Vec::new(),
    })
}

/// Parses SEC pipe-delimited `master.idx` / `xbrl.idx` after the `-----` separator.
pub fn parse_daily_index(
    body: &[u8],
    index_date: &str,
    since_date: Option<&str>,
    as_of: &str,
) -> Result<DailyDelta> {
    validate_date(index_date)?;
    validate_date(as_of)?;
    if let Some(since) = since_date {
        validate_date(since)?;
    }
    let text = std::str::from_utf8(body)
        .map_err(|_| Error::Source("SEC daily index is not UTF-8".into()))?;
    let mut lines = text.lines();
    let found_sep = lines
        .by_ref()
        .take(MAX_DAILY_INDEX_HEADER_LINES)
        .any(|line| {
            let t = line.trim();
            t.len() >= 5 && t.bytes().all(|b| b == b'-')
        });
    if !found_sep {
        return Err(Error::Source(
            "SEC daily index missing dashed header".into(),
        ));
    }

    let mut total_rows = 0_usize;
    let mut seen_lines = 0_usize;
    let mut affected_ciks: BTreeMap<String, BTreeSet<DeltaTrigger>> = BTreeMap::new();
    for line in lines {
        seen_lines = seen_lines
            .checked_add(1)
            .ok_or_else(|| Error::Limit("SEC daily index line overflow".into()))?;
        if seen_lines > MAX_DAILY_INDEX_LINES {
            return Err(Error::Limit("SEC daily index line count exceeded".into()));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if total_rows >= MAX_DAILY_INDEX_ROWS {
            return Err(Error::Limit("SEC daily index row count exceeded".into()));
        }
        total_rows = total_rows
            .checked_add(1)
            .ok_or_else(|| Error::Limit("row count overflow".into()))?;
        if let Some((cik, trigger)) = parse_daily_index_row(trimmed, since_date, as_of)? {
            affected_ciks.entry(cik).or_default().insert(trigger);
        }
    }
    Ok(DailyDelta {
        index_date: index_date.to_owned(),
        total_rows,
        affected_ciks,
    })
}

fn parse_daily_index_row(
    trimmed: &str,
    since_date: Option<&str>,
    as_of: &str,
) -> Result<Option<(String, DeltaTrigger)>> {
    let mut parts = trimmed.split('|');
    let cik_raw = parts
        .next()
        .ok_or_else(|| Error::Source("missing CIK".into()))?;
    let _company = parts
        .next()
        .ok_or_else(|| Error::Source("missing company".into()))?;
    let form_raw = parts
        .next()
        .ok_or_else(|| Error::Source("missing form".into()))?;
    let date_raw = parts
        .next()
        .ok_or_else(|| Error::Source("missing date".into()))?;
    let _filename = parts
        .next()
        .ok_or_else(|| Error::Source("missing filename".into()))?;
    if parts.next().is_some() {
        return Err(Error::Source(
            "SEC daily index row has extra columns".into(),
        ));
    }
    let cik = normalize_cik(cik_raw.trim())?;
    let date_filed = normalize_idx_date(date_raw.trim())?;
    if since_date.is_some_and(|since| date_filed.as_str() <= since) || date_filed.as_str() > as_of {
        return Ok(None);
    }
    let trigger = match form_raw.trim() {
        "10-K" | "10-K/A" | "10-KT" | "10-KT/A" | "20-F" | "20-F/A" | "40-F" | "40-F/A" => {
            Some(DeltaTrigger::Annual)
        }
        "10-Q" | "10-Q/A" | "10-QT" | "10-QT/A" => Some(DeltaTrigger::Quarterly),
        "8-K" | "8-K/A" => Some(DeltaTrigger::PossibleNonReliance8K),
        "10" => Some(DeltaTrigger::CorporateEventForm10),
        f if f.starts_with("10-12B") || f.starts_with("10-12G") => {
            Some(DeltaTrigger::CorporateEventForm10)
        }
        _ => None,
    };
    Ok(trigger.map(|t| (cik, t)))
}

fn normalize_idx_date(raw: &str) -> Result<String> {
    if raw.len() == 8 && raw.bytes().all(|b| b.is_ascii_digit()) {
        let y = raw
            .get(0..4)
            .ok_or_else(|| Error::Source("invalid idx year".into()))?;
        let m = raw
            .get(4..6)
            .ok_or_else(|| Error::Source("invalid idx month".into()))?;
        let d = raw
            .get(6..8)
            .ok_or_else(|| Error::Source("invalid idx day".into()))?;
        let iso = format!("{y}-{m}-{d}");
        validate_date(&iso)?;
        return Ok(iso);
    }
    validate_date(raw)?;
    Ok(raw.to_owned())
}

fn normalize_cik(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 10 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Invalid(format!("invalid SEC CIK: {raw}")));
    }
    let num = trimmed
        .parse::<u64>()
        .map_err(|_| Error::Invalid(format!("invalid SEC CIK: {raw}")))?;
    if num == 0 {
        return Err(Error::Invalid("SEC CIK must be non-zero".into()));
    }
    Ok(format!("{num:010}"))
}

fn parse_json_cik(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    normalize_cik(&text).ok()
}

fn parse_sic(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if (text.len() == 3 || text.len() == 4) && text.bytes().all(|b| b.is_ascii_digit()) {
        if text.len() == 3 {
            Some(format!("0{text}"))
        } else {
            Some(text)
        }
    } else {
        None
    }
}

fn parse_optional_fy(value: Option<&Value>) -> Result<Option<i32>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::Number(n)) => {
            let fy = n
                .as_i64()
                .ok_or_else(|| Error::Source("SEC fact fy not integer".into()))?;
            Ok(Some(i32::try_from(fy).map_err(|_| {
                Error::Source("SEC fact fy out of range".into())
            })?))
        }
        Some(Value::String(s)) => {
            Ok(Some(s.trim().parse::<i32>().map_err(|_| {
                Error::Source("SEC fact fy invalid".into())
            })?))
        }
        _ => Err(Error::Source("SEC fact fy has invalid type".into())),
    }
}

fn parse_fact_decimal(value: &Value) -> Result<String> {
    let raw = match value {
        Value::Number(n) => n.to_string(),
        Value::String(s) if s.len() <= 128 => s.trim().to_owned(),
        _ => return Err(Error::Source("SEC fact val is not numeric".into())),
    };
    let parsed = Decimal::from_str_exact(&raw)
        .or_else(|_| Decimal::from_scientific(&raw))
        .map_err(|_| Error::Source(format!("SEC fact val is not exact Decimal: {raw}")))?;
    Ok(parsed.to_string())
}

fn json_column<'a>(value: &'a Value, name: &str) -> Result<&'a [Value]> {
    let col = value
        .get(name)
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Source(format!("SEC column {name} missing")))?;
    if col.len() > MAX_SUBMISSION_ROWS {
        return Err(Error::Limit(format!("SEC column {name} exceeds ceiling")));
    }
    Ok(col)
}

fn required_clean_str(value: &Value, max_len: usize, label: &str) -> Result<String> {
    let s = value
        .as_str()
        .ok_or_else(|| Error::Source(format!("SEC {label} must be string")))?
        .trim();
    if s.is_empty() || s.len() > max_len || s.chars().any(char::is_control) {
        return Err(Error::Source(format!("SEC {label} invalid")));
    }
    Ok(s.to_owned())
}

fn optional_clean_text(value: Option<&Value>, max_len: usize) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > max_len || s.chars().any(char::is_control) {
                return Err(Error::Source("SEC text field exceeds bounds".into()));
            }
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        _ => Err(Error::Source("SEC optional text is not string".into())),
    }
}

fn clean_text_or_empty(value: Option<&Value>, max_len: usize) -> Result<String> {
    match value {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => {
            if s.len() > max_len || s.chars().any(char::is_control) {
                return Err(Error::Source("SEC text field exceeds bounds".into()));
            }
            Ok(s.trim().to_owned())
        }
        _ => Err(Error::Source("SEC optional text is not string".into())),
    }
}

fn validate_accession(accession: &str) -> Result<()> {
    if accession.len() != 20
        || accession.get(10..11) != Some("-")
        || accession.get(13..14) != Some("-")
        || !accession.bytes().enumerate().all(|(i, b)| {
            if i == 10 || i == 13 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return Err(Error::Source(format!("invalid SEC accession: {accession}")));
    }
    Ok(())
}

fn date_from_timestamp(ts: &str) -> Result<String> {
    let date = ts
        .get(..10)
        .ok_or_else(|| Error::Invalid("timestamp missing date".into()))?;
    validate_date(date)?;
    Ok(date.to_owned())
}

#[cfg(test)]
fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; IO_CHUNK_BYTES];
    let mut total = 0_u64;
    for _ in 0..MAX_ARCHIVE_READ_STEPS {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(format!("{:x}", hasher.finalize()));
        }
        let n_u64 = u64::try_from(n).map_err(|_| Error::Limit("file read length".into()))?;
        total = total
            .checked_add(n_u64)
            .ok_or_else(|| Error::Limit("archive byte counter overflow".into()))?;
        if total > MAX_BULK_ARCHIVE_BYTES {
            return Err(Error::Limit(format!(
                "SEC bulk archive exceeds {MAX_BULK_ARCHIVE_BYTES} bytes"
            )));
        }
        let slice = buf
            .get(..n)
            .ok_or_else(|| Error::Integrity("invalid read length".into()))?;
        hasher.update(slice);
    }
    Err(Error::Limit(format!(
        "SEC bulk archive exceeds {MAX_BULK_ARCHIVE_BYTES} bytes"
    )))
}

fn read_exact_vec(reader: &mut impl Read, len: usize) -> Result<Vec<u8>> {
    if len > 65_535 {
        return Err(Error::Limit("ZIP header field exceeds u16 ceiling".into()));
    }
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| Error::Limit("ZIP header buffer allocation failed".into()))?;
    buf.resize(len, 0_u8);
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_exact_arr<const N: usize>(reader: &mut impl Read) -> Result<[u8; N]> {
    let mut buf = [0_u8; N];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn slice_arr<const N: usize>(slice: &[u8], offset: usize) -> Result<[u8; N]> {
    let end = offset
        .checked_add(N)
        .ok_or_else(|| Error::Integrity("offset overflow".into()))?;
    slice
        .get(offset..end)
        .ok_or_else(|| Error::Integrity("truncated binary field".into()))?
        .try_into()
        .map_err(|_| Error::Integrity("invalid binary slice".into()))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use flate2::{Compression, write::DeflateEncoder};

    use super::*;

    #[derive(Clone, Copy)]
    enum EntryMode {
        StoreKnown,
        DeflateKnown,
        DeflateDescriptorWithSig,
        DeflateDescriptorNoSig,
        StoreZip64Extra,
    }

    struct ZipSpec<'a> {
        name: &'a str,
        data: &'a [u8],
        mode: EntryMode,
        override_crc: Option<u32>,
        extra_flags: u16,
    }

    impl<'a> ZipSpec<'a> {
        fn new(name: &'a str, data: &'a [u8], mode: EntryMode) -> Self {
            Self {
                name,
                data,
                mode,
                override_crc: None,
                extra_flags: 0,
            }
        }
    }

    fn build_synthetic_zip(entries: &[ZipSpec<'_>]) -> Result<Vec<u8>> {
        let (mut out, mut cd) = (Vec::new(), Vec::new());
        for spec in entries {
            let local_offset =
                u32::try_from(out.len()).map_err(|_| Error::Limit("offset".into()))?;
            let crc = match spec.override_crc {
                Some(override_crc) => override_crc,
                None => crc32fast::hash(spec.data),
            };
            let uncomp_len =
                u32::try_from(spec.data.len()).map_err(|_| Error::Limit("len".into()))?;
            let (method, compressed) = match spec.mode {
                EntryMode::StoreKnown | EntryMode::StoreZip64Extra => {
                    (ZIP_METHOD_STORE, spec.data.to_vec())
                }
                _ => {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(spec.data)?;
                    (ZIP_METHOD_DEFLATE, enc.finish()?)
                }
            };
            let comp_len =
                u32::try_from(compressed.len()).map_err(|_| Error::Limit("clen".into()))?;
            let descriptor = matches!(
                spec.mode,
                EntryMode::DeflateDescriptorWithSig | EntryMode::DeflateDescriptorNoSig
            );
            let flags = spec.extra_flags
                | if descriptor {
                    ZIP_FLAG_DATA_DESCRIPTOR
                } else {
                    0
                };
            let (lfh_crc, lfh_comp, lfh_uncomp, extra) = match spec.mode {
                EntryMode::DeflateDescriptorWithSig | EntryMode::DeflateDescriptorNoSig => {
                    (0_u32, 0_u32, 0_u32, Vec::new())
                }
                EntryMode::StoreZip64Extra => {
                    let mut x = Vec::new();
                    x.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
                    x.extend_from_slice(&16_u16.to_le_bytes());
                    x.extend_from_slice(&u64::from(uncomp_len).to_le_bytes());
                    x.extend_from_slice(&u64::from(comp_len).to_le_bytes());
                    (crc, u32::MAX, u32::MAX, x)
                }
                _ => (crc, comp_len, uncomp_len, Vec::new()),
            };
            let name_bytes = spec.name.as_bytes();
            let name_len =
                u16::try_from(name_bytes.len()).map_err(|_| Error::Limit("nlen".into()))?;
            let extra_len = u16::try_from(extra.len()).map_err(|_| Error::Limit("elen".into()))?;
            for bytes in [
                ZIP_LOCAL_HEADER_SIG.to_le_bytes().as_slice(),
                &20_u16.to_le_bytes(),
                &flags.to_le_bytes(),
                &method.to_le_bytes(),
                &0_u32.to_le_bytes(),
                &lfh_crc.to_le_bytes(),
                &lfh_comp.to_le_bytes(),
                &lfh_uncomp.to_le_bytes(),
                &name_len.to_le_bytes(),
                &extra_len.to_le_bytes(),
                name_bytes,
                &extra,
                &compressed,
            ] {
                out.extend_from_slice(bytes);
            }
            if matches!(spec.mode, EntryMode::DeflateDescriptorWithSig) {
                out.extend_from_slice(&ZIP_DATA_DESC_SIG.to_le_bytes());
            }
            if descriptor {
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&comp_len.to_le_bytes());
                out.extend_from_slice(&uncomp_len.to_le_bytes());
            }
            cd.push((
                name_bytes.to_vec(),
                local_offset,
                crc,
                comp_len,
                uncomp_len,
                flags,
                method,
            ));
        }
        let cd_offset = u32::try_from(out.len()).map_err(|_| Error::Limit("cd offset".into()))?;
        for (name_bytes, local_offset, crc, comp_len, uncomp_len, flags, method) in &cd {
            let name_len =
                u16::try_from(name_bytes.len()).map_err(|_| Error::Limit("cd name".into()))?;
            for bytes in [
                ZIP_CENTRAL_DIR_SIG.to_le_bytes().as_slice(),
                &20_u16.to_le_bytes(),
                &20_u16.to_le_bytes(),
                &flags.to_le_bytes(),
                &method.to_le_bytes(),
                &0_u32.to_le_bytes(),
                &crc.to_le_bytes(),
                &comp_len.to_le_bytes(),
                &uncomp_len.to_le_bytes(),
                &name_len.to_le_bytes(),
                &[0_u8; 12],
                &local_offset.to_le_bytes(),
                name_bytes,
            ] {
                out.extend_from_slice(bytes);
            }
        }
        let cd_len = u32::try_from(out.len())
            .map_err(|_| Error::Limit("cd end".into()))?
            .checked_sub(cd_offset)
            .ok_or_else(|| Error::Integrity("cd underflow".into()))?;
        let count_u16 = u16::try_from(cd.len()).map_err(|_| Error::Limit("cd count".into()))?;
        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&count_u16.to_le_bytes());
        out.extend_from_slice(&count_u16.to_le_bytes());
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        Ok(out)
    }

    #[test]
    fn zip_reader_streams_store_deflate_zip64_and_data_descriptors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let zip_path = dir.path().join("mixed.zip");
        let zip_bytes = build_synthetic_zip(&[
            ZipSpec::new("store.txt", b"plain store", EntryMode::StoreKnown),
            ZipSpec::new(
                "deflate.txt",
                b"deflate known repeated repeated",
                EntryMode::DeflateKnown,
            ),
            ZipSpec::new(
                "dd_sig.json",
                br#"{"dd":"sig"}"#,
                EntryMode::DeflateDescriptorWithSig,
            ),
            ZipSpec::new(
                "dd_nosig.json",
                br#"{"dd":"nosig"}"#,
                EntryMode::DeflateDescriptorNoSig,
            ),
            ZipSpec::new("zip64.txt", b"zip64 payload", EntryMode::StoreZip64Extra),
        ])?;
        fs::write(&zip_path, &zip_bytes)?;
        let mut seen = BTreeMap::new();
        let count = stream_zip_members(BufReader::new(File::open(&zip_path)?), |name, bytes| {
            seen.insert(name.to_owned(), bytes.to_vec());
            Ok(())
        })?;
        assert_eq!(count, 5);
        assert_eq!(
            seen.get("store.txt").map(Vec::as_slice),
            Some(b"plain store".as_slice())
        );
        assert_eq!(
            seen.get("deflate.txt").map(Vec::as_slice),
            Some(b"deflate known repeated repeated".as_slice())
        );
        assert_eq!(
            seen.get("dd_sig.json").map(Vec::as_slice),
            Some(br#"{"dd":"sig"}"#.as_slice())
        );
        assert_eq!(
            seen.get("dd_nosig.json").map(Vec::as_slice),
            Some(br#"{"dd":"nosig"}"#.as_slice())
        );
        assert_eq!(
            seen.get("zip64.txt").map(Vec::as_slice),
            Some(b"zip64 payload".as_slice())
        );
        Ok(())
    }

    #[test]
    fn zip_reader_rejects_crc_mismatch_path_traversal_encryption_and_zip_bomb() -> Result<()> {
        let bad_crc = build_synthetic_zip(&[ZipSpec {
            override_crc: Some(0xdead_beef),
            ..ZipSpec::new("bad.json", b"corrupt", EntryMode::DeflateKnown)
        }])?;
        assert!(matches!(
            stream_zip_members(Cursor::new(&bad_crc), |_, _| Ok(())),
            Err(Error::Integrity(_))
        ));
        for bad_name in [
            "/etc/passwd",
            "sub/file.json",
            "sub\\file.json",
            "..",
            "a\0b",
        ] {
            let bad_path =
                build_synthetic_zip(&[ZipSpec::new(bad_name, b"x", EntryMode::StoreKnown)])?;
            assert!(matches!(
                stream_zip_members(Cursor::new(&bad_path), |_, _| Ok(())),
                Err(Error::Integrity(_))
            ));
        }
        let encrypted = build_synthetic_zip(&[ZipSpec {
            extra_flags: ZIP_FLAG_ENCRYPTED,
            ..ZipSpec::new("enc.json", b"secret", EntryMode::StoreKnown)
        }])?;
        assert!(matches!(
            stream_zip_members(Cursor::new(&encrypted), |_, _| Ok(())),
            Err(Error::Integrity(_))
        ));
        let bomb_zip = build_synthetic_zip(&[ZipSpec::new(
            "bomb.json",
            &[b'A'; 4096],
            EntryMode::DeflateDescriptorWithSig,
        )])?;
        assert!(matches!(
            stream_zip_members_with_limit(Cursor::new(&bomb_zip), 1024, |_, _| Ok(())),
            Err(Error::Limit(_))
        ));
        Ok(())
    }

    #[test]
    fn sec_bulk_store_ingests_submissions_companyfacts_and_incremental_updates() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (db_path, sub_zip_path, facts_zip_path) = (
            dir.path().join("sec_bulk.sqlite3"),
            dir.path().join("submissions.zip"),
            dir.path().join("companyfacts.zip"),
        );
        let history_json = serde_json::to_vec(&serde_json::json!({
            "form": ["10-K", "4"], "accessionNumber": ["0000000001-24-000001", "0000000001-24-000002"],
            "filingDate": ["2024-02-15", "2024-03-01"], "reportDate": ["2023-12-31", ""],
            "primaryDocument": ["k2023.htm", "form4.xml"], "items": ["", ""]
        }))?;
        let primary_sub_json = serde_json::to_vec(&serde_json::json!({
            "cik": "0000000001", "name": "Example Corp.", "sic": "3571", "sicDescription": "ELECTRONIC COMPUTERS",
            "filings": { "recent": {
                "form": ["10-K", "10-K/A", "10-Q", "DEF 14A", "10-12B", "8-K", "8-K/A", "8-K"],
                "accessionNumber": [
                    "0000000001-26-000010", "0000000001-26-000011", "0000000001-26-000012",
                    "0000000001-26-000013", "0000000001-26-000014", "0000000001-26-000015",
                    "0000000001-26-000016", "0000000001-26-000017"
                ],
                "filingDate": ["2026-02-10", "2026-02-20", "2026-05-05", "2026-04-01", "2026-01-15", "2026-06-01", "2026-06-10", "2026-07-01"],
                "reportDate": ["2025-12-31", "2025-12-31", "2026-03-31", "", "", "", "", ""],
                "primaryDocument": ["k2025.htm", "ka2025.htm", "q1.htm", "proxy.htm", "form10.htm", "k8_201.htm", "k8_402.htm", "k8_701.htm"],
                "items": ["", "", "", "", "", "2.01,9.01", ["4.02"], "7.01"]
            } }
        }))?;
        fs::write(
            &sub_zip_path,
            build_synthetic_zip(&[
                ZipSpec::new(
                    "CIK0000000001-submissions-001.json",
                    &history_json,
                    EntryMode::DeflateDescriptorWithSig,
                ),
                ZipSpec::new(
                    "CIK0000000001.json",
                    &primary_sub_json,
                    EntryMode::DeflateKnown,
                ),
                ZipSpec::new("readme.txt", b"ignored", EntryMode::StoreKnown),
            ])?,
        )?;
        let facts_json = serde_json::to_vec(&serde_json::json!({
            "cik": 1, "entityName": "Example Corp.",
            "facts": {
                "us-gaap": { "Revenues": { "units": { "USD": [{
                    "start": "2025-01-01", "end": "2025-12-31", "val": 1250000000.50,
                    "accn": "0000000001-26-000010", "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-10"
                }] } } },
                "dei": { "EntityCommonStockSharesOutstanding": { "units": { "shares": [{
                    "end": "2026-02-01", "val": 100000000, "accn": "0000000001-26-000010",
                    "fy": 2025, "fp": "FY", "form": "10-K", "filed": "2026-02-10"
                }] } } },
                "ifrs-full": { "Revenue": { "units": { "USD": [] } } }
            }
        }))?;
        fs::write(
            &facts_zip_path,
            build_synthetic_zip(&[ZipSpec::new(
                "CIK0000000001.json",
                &facts_json,
                EntryMode::DeflateDescriptorNoSig,
            )])?,
        )?;

        let mut store = SecBulkStore::open(&db_path)?;
        let sub_stats = store.ingest_submissions_zip(
            &sub_zip_path,
            "2026-12-09",
            "2026-12-10T00:00:00Z",
            SEC_BULK_SUBMISSIONS_URL,
        )?;
        assert_eq!(
            (
                sub_stats.issuers_processed,
                sub_stats.filings_upserted,
                sub_stats.skipped_entries
            ),
            (1, 8, 1)
        );
        let fact_stats = store.ingest_companyfacts_zip(
            &facts_zip_path,
            "2026-12-10T01:00:00Z",
            SEC_BULK_COMPANYFACTS_URL,
        )?;
        assert_eq!(
            (fact_stats.issuers_processed, fact_stats.facts_upserted),
            (1, 2)
        );
        assert_eq!(store.issuer_count()?, 1);

        let issuer = store
            .issuer("1")?
            .ok_or_else(|| Error::NotFound("issuer".into()))?;
        assert_eq!(issuer.cik, "0000000001");
        assert_eq!(issuer.sic.as_deref(), Some("3571"));
        assert!(issuer.submissions_sha256.is_some() && issuer.facts_sha256.is_some());

        let filings = store.filings_for_cik("0000000001")?;
        assert_eq!(filings.len(), 8);
        assert!(
            filings
                .iter()
                .any(|f| f.form == "10-K/A" && f.amended_annual)
        );
        assert!(filings.iter().any(|f| f.form == "8-K/A" && f.non_reliance));
        assert!(filings.iter().any(|f| f.form == "8-K" && !f.non_reliance));
        assert!(filings.iter().any(|f| f.form == "10-12B"));
        assert!(
            !filings
                .iter()
                .any(|f| f.primary_document == "k8_701.htm" || f.form == "4")
        );
        assert_eq!(
            store
                .facts_for_cik("0000000001", "Revenues")?
                .first()
                .map(|r| r.val.as_str()),
            Some("1250000000.5")
        );
        assert_eq!(
            store
                .facts_for_cik("0000000001", "EntityCommonStockSharesOutstanding")?
                .first()
                .map(|r| r.taxonomy.as_str()),
            Some("dei")
        );
        assert_eq!(
            store.watermark(BulkFeed::Submissions)?.map(|w| w.last_date),
            Some("2026-12-09".into())
        );
        assert_eq!(
            store
                .watermark(BulkFeed::CompanyFacts)?
                .map(|w| w.last_date),
            Some("2026-12-10".into())
        );

        let refreshed_facts = serde_json::to_vec(&serde_json::json!({
            "cik": "0000000001", "entityName": "Example Corp.",
            "facts": { "us-gaap": { "Revenues": { "units": { "USD": [{
                "start": "2025-01-01", "end": "2025-12-31", "val": "1250000001.25",
                "accn": "0000000001-26-000011", "fy": 2025, "fp": "FY", "form": "10-K/A", "filed": "2026-02-20"
            }] } } } }
        }))?;
        assert_eq!(
            store.upsert_companyfacts_json(
                "0000000001",
                &refreshed_facts,
                "2026-12-10T02:00:00Z"
            )?,
            1
        );
        assert_eq!(
            store
                .facts_for_cik("0000000001", "Revenues")?
                .first()
                .map(|r| r.val.as_str()),
            Some("1250000001.25")
        );
        store.set_watermark(&WatermarkUpdate {
            feed: BulkFeed::Submissions,
            last_date: "2026-12-10",
            source_url: SEC_BULK_SUBMISSIONS_URL,
            archive_sha256: None,
            updated_at: "2026-12-10T03:00:00Z",
        })?;
        assert_eq!(
            store.watermark(BulkFeed::Submissions)?.map(|w| w.last_date),
            Some("2026-12-10".into())
        );
        assert_eq!(BulkFeed::Submissions.as_str(), "submissions");
        assert_eq!(BulkFeed::CompanyFacts.as_str(), "companyfacts");
        Ok(())
    }

    #[test]
    fn stale_submissions_archive_is_rejected_before_any_row_is_written() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = SecBulkStore::open(&dir.path().join("sec_bulk.sqlite3"))?;
        let write_zip = |name: &str, entity: &str| -> Result<std::path::PathBuf> {
            let json = serde_json::to_vec(&serde_json::json!({
                "cik": "0000000001", "name": entity, "sic": "3571", "sicDescription": "ELECTRONIC COMPUTERS",
                "filings": { "recent": {
                    "form": ["10-K"], "accessionNumber": ["0000000001-26-000010"],
                    "filingDate": ["2026-02-10"], "reportDate": ["2025-12-31"],
                    "primaryDocument": ["k2025.htm"], "items": [""]
                } }
            }))?;
            let path = dir.path().join(name);
            fs::write(
                &path,
                build_synthetic_zip(&[ZipSpec::new(
                    "CIK0000000001.json",
                    &json,
                    EntryMode::DeflateKnown,
                )])?,
            )?;
            Ok(path)
        };
        let newer = write_zip("newer.zip", "Newer Name Corp.")?;
        let older = write_zip("older.zip", "Older Name Corp.")?;
        store.ingest_submissions_zip(
            &newer,
            "2026-12-09",
            "2026-12-10T00:00:00Z",
            SEC_BULK_SUBMISSIONS_URL,
        )?;
        let result = store.ingest_submissions_zip(
            &older,
            "2026-12-01",
            "2026-12-10T01:00:00Z",
            SEC_BULK_SUBMISSIONS_URL,
        );
        assert!(matches!(result, Err(Error::Integrity(_))));
        assert_eq!(
            store.issuer("1")?.map(|issuer| issuer.entity_name),
            Some("Newer Name Corp.".into())
        );
        assert_eq!(
            store.watermark(BulkFeed::Submissions)?.map(|w| w.last_date),
            Some("2026-12-09".into())
        );
        Ok(())
    }

    #[test]
    fn stream_reader_to_file_hashes_enforces_limit_and_renames() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (dest, data) = (
            dir.path().join("archive.zip"),
            b"synthetic bulk archive bytes",
        );
        let downloaded = stream_reader_to_file(Cursor::new(data), &dest, 1024)?;
        let expected_len = u64::try_from(data.len()).map_err(|_| Error::Limit("len".into()))?;
        assert_eq!(downloaded.bytes, expected_len);
        assert_eq!(downloaded.sha256, sha256(data));
        assert_eq!(fs::read(&dest)?, data);
        assert_eq!(sha256_file(&dest)?, sha256(data));
        let too_big = dir.path().join("too_big.zip");
        assert!(matches!(
            stream_reader_to_file(Cursor::new(data), &too_big, 8),
            Err(Error::Limit(_))
        ));
        assert!(!too_big.exists());
        Ok(())
    }

    #[test]
    fn daily_index_endpoint_request_and_parse_filter_by_watermark() -> Result<()> {
        assert_eq!(
            daily_index_endpoint("2026-12-09", DailyIndexFeed::Master)?,
            "Archives/edgar/daily-index/2026/QTR4/master.20261209.idx"
        );
        assert_eq!(
            daily_index_endpoint("2026-01-15", DailyIndexFeed::Xbrl)?,
            "Archives/edgar/daily-index/2026/QTR1/xbrl.20260115.idx"
        );
        let req = daily_index_request("2026-07-02", DailyIndexFeed::Master)?;
        assert_eq!(req.dataset, Dataset::SecDailyIndex);
        assert!(req.service == Service::Sec);
        assert_eq!(
            req.endpoint,
            "Archives/edgar/daily-index/2026/QTR3/master.20260702.idx"
        );

        let idx = b"\
Description: Master Index of EDGAR Dissemination Feed
CIK|Company Name|Form Type|Date Filed|Filename
--------------------------------------------------------------------------------
320193|Apple Inc.|10-K|2026-12-08|edgar/data/320193/a.txt
320193|Apple Inc.|10-K/A|2026-12-09|edgar/data/320193/b.txt
789019|MICROSOFT CORP|10-Q|2026-12-09|edgar/data/789019/c.txt
789019|MICROSOFT CORP|8-K|2026-12-09|edgar/data/789019/d.txt
1067983|BERKSHIRE HATHAWAY|10-12G/A|2026-12-09|edgar/data/1067983/e.txt
1067983|BERKSHIRE HATHAWAY|4|2026-12-09|edgar/data/1067983/f.txt
1067983|BERKSHIRE HATHAWAY|8-K/A|2026-12-10|edgar/data/1067983/g.txt
";
        let delta = parse_daily_index(idx, "2026-12-09", Some("2026-12-08"), "2026-12-09")?;
        assert_eq!(delta.total_rows, 7);
        assert_eq!(delta.affected_ciks.len(), 3);
        assert_eq!(
            delta.affected_ciks.get("0000320193"),
            Some(&BTreeSet::from([DeltaTrigger::Annual]))
        );
        assert_eq!(
            delta.affected_ciks.get("0000789019"),
            Some(&BTreeSet::from([
                DeltaTrigger::Quarterly,
                DeltaTrigger::PossibleNonReliance8K
            ]))
        );
        assert_eq!(
            delta.affected_ciks.get("0001067983"),
            Some(&BTreeSet::from([DeltaTrigger::CorporateEventForm10]))
        );
        Ok(())
    }

    #[test]
    fn companyfacts_parser_enforces_unit_ceiling_and_pure_submissions_parsing() -> Result<()> {
        let mut units = Map::new();
        for idx in 0..=MAX_UNITS_PER_CONCEPT {
            units.insert(format!("U{idx}"), Value::Array(Vec::new()));
        }
        let payload = serde_json::to_vec(&serde_json::json!({
            "cik": 1,
            "entityName": "Bounded Corp",
            "facts": {
                "us-gaap": {
                    "Revenues": { "units": Value::Object(units) }
                }
            }
        }))?;
        assert!(matches!(
            parse_companyfacts_payload("0000000001", &payload),
            Err(Error::Limit(_))
        ));

        let sub = serde_json::to_vec(&serde_json::json!({
            "cik": 1,
            "name": "Bounded Corp",
            "filings": {
                "recent": {
                    "form": ["10-K"],
                    "accessionNumber": ["0000000001-26-000001"],
                    "filingDate": ["2026-02-01"],
                    "primaryDocument": ["k.htm"]
                }
            }
        }))?;
        let parsed = parse_submissions_payload("0000000001", &sub, Some("2026-12-09"))?;
        assert_eq!(parsed.entity_name, "Bounded Corp");
        assert_eq!(parsed.filings.len(), 1);
        Ok(())
    }

    #[test]
    fn bulk_ingest_handles_real_sec_quirks_and_reconstructs_companyfacts() -> Result<()> {
        let valid_doc = clean_primary_document(&serde_json::Value::String("ctvz..txt".into()))?;
        assert_eq!(valid_doc, "ctvz..txt");
        let valid_xslt =
            clean_primary_document(&serde_json::Value::String("xslF345X03/doc.xml".into()))?;
        assert_eq!(valid_xslt, "xslF345X03/doc.xml");
        assert!(clean_primary_document(&serde_json::Value::String("../evil.htm".into())).is_err());
        assert!(clean_primary_document(&serde_json::Value::String("a/../b.htm".into())).is_err());

        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("bulk_quirks.sqlite3");
        let sub_zip = dir.path().join("submissions.zip");
        let facts_zip = dir.path().join("companyfacts.zip");

        let sub_json = serde_json::to_vec(&serde_json::json!({
            "cik": "0000794929",
            "name": "Quirk Corp.",
            "sic": "3571",
            "sicDescription": "ELECTRONIC COMPUTERS",
            "filings": { "recent": {
                "form": ["10-K"],
                "accessionNumber": ["0000794929-26-000001"],
                "filingDate": ["2026-02-10"],
                "reportDate": ["2025-12-31"],
                "primaryDocument": ["ctvz..txt"],
                "items": [""]
            }}
        }))?;
        fs::write(
            &sub_zip,
            build_synthetic_zip(&[
                ZipSpec::new("CIK0000794929.json", &sub_json, EntryMode::DeflateKnown),
                ZipSpec::new("CIK0000999999.json", b"{}", EntryMode::StoreKnown),
            ])?,
        )?;

        let facts_json = serde_json::to_vec(&serde_json::json!({
            "entityName": "Quirk Corp.",
            "facts": {
                "us-gaap": {
                    "Revenues": { "units": { "USD": [{
                        "accn": "0000794929-26-000001",
                        "filed": "2026-02-10",
                        "end": "2025-12-31",
                        "start": "2025-01-01",
                        "form": "10-K",
                        "fp": "FY",
                        "fy": 2025,
                        "val": 1234567
                    }] } }
                }
            }
        }))?;
        fs::write(
            &facts_zip,
            build_synthetic_zip(&[
                ZipSpec::new("CIK0000794929.json", &facts_json, EntryMode::DeflateKnown),
                ZipSpec::new("CIK0000999999.json", b"{}", EntryMode::StoreKnown),
            ])?,
        )?;

        let mut store = SecBulkStore::open(&db_path)?;
        let sub_stats = store.ingest_submissions_zip(
            &sub_zip,
            "2026-12-09",
            "2026-12-09T12:00:00Z",
            "sec://submissions.zip",
        )?;
        assert_eq!(sub_stats.issuers_processed, 1);
        assert_eq!(sub_stats.skipped_entries, 1);

        let facts_stats = store.ingest_companyfacts_zip(
            &facts_zip,
            "2026-12-09T12:00:00Z",
            "sec://companyfacts.zip",
        )?;
        assert_eq!(facts_stats.issuers_processed, 1);
        assert_eq!(facts_stats.skipped_entries, 1);
        assert_eq!(facts_stats.facts_upserted, 1);

        let reconstructed = store
            .reconstruct_companyfacts_payload(
                "0000794929",
                "cik:0000794929",
                "2026-12-09T12:00:00Z",
            )?
            .ok_or_else(|| Error::Integrity("missing reconstructed payload".into()))?;
        let parsed = serde_json::from_slice::<Value>(&reconstructed.bytes)?;
        assert_eq!(
            parsed.get("cik").and_then(Value::as_str),
            Some("0000794929")
        );
        assert_eq!(
            parsed
                .get("facts")
                .and_then(|f| f.get("us-gaap"))
                .and_then(|g| g.get("Revenues"))
                .and_then(|c| c.get("units"))
                .and_then(|u| u.get("USD"))
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
        Ok(())
    }
}
