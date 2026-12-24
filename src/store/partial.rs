//! Partial pulls: only the files of a zstd:chunked layer that are not stored yet.
//!
//! Such a layer is a tar packed with zstd, with the contents of each file in frames of
//! their own. Behind the tar come a list of its files (the sha256, owner, mode and place
//! of each) and its tar-split: the tar without the contents of its files. The manifest
//! says where both are and gives the digest of the list, which gives the tar-split's.
//!
//! [`Plan::tar`] gives the layer's tar again, byte for byte: the tar-split, with the
//! contents of each file from the store or from the registry. A partial pull cannot check
//! the blob's digest, so the caller must check that the tar's digest is the layer's diff_id.

use super::layer::{hex, is_kept_xattr};
use super::object::{Meta, ObjectStore, Opened};
use super::zstd::ZstdFrames;
use crate::image::manifest::Descriptor;
use crate::image::reference::is_digest;
use crate::image::registry::sha256_hex;
use crate::{Error, ErrorKind, Result, base64};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Cursor, Read};
use std::ops::Range;

/// Missing files closer than this in the blob come with one request, and so do the bytes
/// between them: they take about as long as one more request. Measured on python, temurin
/// and nginx updates, it saves two of three requests for 6 to 15% more bytes.
const MIN_GAP: u64 = 128 << 10;

/// Larger blobs join files further apart, so that no layer takes more requests than this.
const MAX_REQUESTS: u64 = 512;

/// The most the packed lists, and the unpacked file list, may take: both are in memory.
/// The list has about 300 bytes for each file.
const MAX_LIST: u64 = 128 << 20;

/// The most a record of the tar-split may take, which is read into memory whole. The
/// longest hold the headers before a file, with long names and xattrs: a few MiB.
const MAX_RECORD: u64 = 8 << 20;

/// Opens a range of the layer's blob as a stream.
pub type OpenRange<'a> = dyn FnMut(&Range<u64>) -> Result<Box<dyn Read + Send>> + 'a;

/// What a partial pull of a layer takes from the store and what from the registry.
pub struct Plan {
    /// The files with contents, in the order of the tar and of the blob.
    files: Vec<PlannedFile>,
    /// The tar-split, packed.
    split: Vec<u8>,
    /// The ranges of the blob to download, in order.
    requests: Vec<Range<u64>>,
    /// The bytes this pull downloads, those of the lists too.
    pub bytes: u64,
}

struct PlannedFile {
    /// The object the file becomes. It starts with the sha256 of the contents.
    key: String,
    size: u64,
    /// Where the blob has the contents, packed.
    at: Range<u64>,
    missing: bool,
}

/// Plan the partial pull of a layer: download the lists and look for its files in
/// `objects`. None when a full pull is better: the layer is not zstd:chunked, has no
/// tar-split, is small, or has little that is stored already.
pub fn plan(
    layer: &Descriptor,
    objects: &ObjectStore,
    open: &mut OpenRange<'_>,
) -> Result<Option<Plan>> {
    let Some(lists) = Lists::of(layer) else {
        return Ok(None);
    };
    if layer.size <= MIN_GAP {
        return Ok(None);
    }
    // One request for both: they are next to each other.
    let both = lists.files.start.min(lists.split.start)..lists.files.end.max(lists.split.end);
    let length = both.end - both.start;
    if both.end > layer.size || length > MAX_LIST {
        return Err(broken(format!(
            "its lists are at {both:?} of {} bytes",
            layer.size
        )));
    }
    let mut packed = Vec::new();
    // Read to its end, an answer leaves its connection to the next request.
    open(&both)?
        .take(length + 1)
        .read_to_end(&mut packed)
        .map_err(|e| broken(format!("reading its lists: {e}")))?;
    if packed.len() as u64 != length {
        return Err(broken(format!(
            "the registry sent {} bytes of its {length} bytes of lists",
            packed.len()
        )));
    }
    let part = |range: &Range<u64>| {
        let from = |offset: u64| (offset - both.start) as usize;
        &packed[from(range.start)..from(range.end)]
    };

    let list = part(&lists.files);
    check(list, lists.files_digest, "file list")?;
    let list: FileList = serde_json::from_reader(BufReader::new(
        ZstdFrames::new(list).take(MAX_LIST), // cut off, it does not parse
    ))
    .map_err(|e| broken(format!("reading its file list: {e}")))?;
    // Without this digest nothing vouches for the tar-split.
    let Some(split_digest) = &list.tar_split_digest else {
        return Ok(None);
    };
    let split = part(&lists.split);
    check(split, split_digest, "tar-split")?;

    let mut files = list
        .entries
        .into_iter()
        .filter(|e| e.kind == "reg" && e.size > 0)
        .map(ListedFile::planned)
        .collect::<Result<Vec<_>>>()?;
    files.sort_by_key(|f| f.at.start);
    let mut end = 0;
    for file in &files {
        if file.at.start < end || file.at.is_empty() || file.at.end > layer.size {
            return Err(broken(format!("its file list has a file at {:?}", file.at)));
        }
        end = file.at.end;
    }
    // A file that comes twice is stored when it comes again.
    let mut coming = HashSet::new();
    for file in &mut files {
        file.missing = !objects.holds(&file.key, file.size) && coming.insert(file.key.clone());
    }

    let missing = files.iter().filter(|f| f.missing).map(|f| &f.at);
    let requests = join(missing, MIN_GAP.max(layer.size / MAX_REQUESTS));
    // The requests alone are not longer than the blob.
    let bytes = length.saturating_add(requests.iter().map(|r| r.end - r.start).sum());
    // For less than a tenth, the check of the whole blob is worth more.
    if bytes > layer.size - layer.size / 10 {
        return Ok(None);
    }
    Ok(Some(Plan {
        files,
        split: split.to_vec(),
        requests,
        bytes,
    }))
}

/// `ranges`, in order, with those joined that have at most `gap` between them.
fn join<'a>(ranges: impl Iterator<Item = &'a Range<u64>>, gap: u64) -> Vec<Range<u64>> {
    let mut joined: Vec<Range<u64>> = Vec::new();
    for range in ranges {
        match joined.last_mut() {
            Some(last) if range.start - last.end <= gap => last.end = range.end,
            _ => joined.push(range.clone()),
        }
    }
    joined
}

fn broken(why: impl Into<String>) -> Error {
    Error::new(
        ErrorKind::Runtime,
        "cannot pull a part of a zstd:chunked layer",
        why,
        "turn partial_pull off",
    )
}

fn check(bytes: &[u8], digest: &str, what: &str) -> Result<()> {
    if digest.strip_prefix("sha256:") == Some(sha256_hex(bytes).as_str()) {
        return Ok(());
    }
    Err(broken(format!("its {what} does not match {digest}")))
}

/// Where a zstd:chunked blob has its lists, from the manifest.
struct Lists<'a> {
    files: Range<u64>,
    files_digest: &'a str,
    split: Range<u64>,
}

impl Lists<'_> {
    /// None for a layer without them, or with lists of a kind podbag does not know.
    fn of(layer: &Descriptor) -> Option<Lists<'_>> {
        let notes = layer.annotations.as_ref()?;
        let files = notes.list_position.as_deref()?;
        // The only type there is so far.
        if files.split(':').nth(3) != Some("1") {
            return None;
        }
        Some(Lists {
            files: position(files)?,
            files_digest: notes.list_digest.as_deref()?,
            split: position(notes.split_position.as_deref()?)?,
        })
    }
}

/// The range `<offset>:<length>` at the start of `text`; None when it is empty.
fn position(text: &str) -> Option<Range<u64>> {
    let mut numbers = text.split(':').map(|n| n.parse::<u64>().ok());
    let (start, length) = (numbers.next()??, numbers.next()??);
    let end = start.checked_add(length)?;
    (length > 0).then_some(start..end)
}

#[derive(Deserialize)]
struct FileList {
    entries: Vec<ListedFile>,
    #[serde(rename = "tarSplitDigest")]
    tar_split_digest: Option<String>,
}

/// An entry of the file list. A large file has more entries, of the type `chunk`, for
/// parts of its contents: the first entry covers them all.
#[derive(Deserialize)]
struct ListedFile {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    uid: u32,
    #[serde(default)]
    gid: u32,
    #[serde(default)]
    mode: u32,
    /// Values in base64.
    #[serde(default)]
    xattrs: HashMap<String, String>,
    #[serde(default)]
    digest: String,
    #[serde(default)]
    offset: u64,
    #[serde(default, rename = "endOffset")]
    end_offset: u64,
}

impl ListedFile {
    /// The file with the key [`super::layer::read_layer`] will give it.
    fn planned(self) -> Result<PlannedFile> {
        let sha256 = match self.digest.strip_prefix("sha256:") {
            Some(hex) if is_digest(&self.digest) => hex,
            _ => return Err(broken(format!("its file list has {:?}", self.digest))),
        };
        let xattrs = self
            .xattrs
            .into_iter()
            .filter(|(name, _)| is_kept_xattr(name))
            .map(|(name, value)| match base64::decode(&value) {
                Some(value) => Ok((name, value)),
                None => Err(broken(format!("its file list has a bad value for {name}"))),
            })
            .collect::<Result<_>>()?;
        let meta = Meta {
            uid: self.uid,
            gid: self.gid,
            mode: self.mode & 0o7777,
            xattrs,
        };
        Ok(PlannedFile {
            key: ObjectStore::key(sha256, &meta),
            size: self.size,
            at: self.offset..self.end_offset,
            missing: true,
        })
    }
}

impl Plan {
    /// The layer's tar. Its files must go to `objects` while it is read: a file that comes
    /// twice is downloaded once.
    pub fn tar<'a>(self, objects: &'a ObjectStore, open: &'a mut OpenRange<'a>) -> Tar<'a> {
        Tar {
            split: BufReader::new(ZstdFrames::new(Cursor::new(self.split))),
            files: self.files.into_iter(),
            objects,
            download: ZstdFrames::new(BufReader::new(Download {
                open,
                requests: self.requests.into_iter(),
                body: Box::new(std::io::empty()),
                at: 0..0,
                stop: 0,
            })),
            part: Part::Headers(Cursor::default()),
        }
    }
}

/// A record of a tar-split: a line of JSON.
#[derive(Deserialize)]
struct SplitRecord {
    #[serde(rename = "type")]
    kind: u8,
    #[serde(default)]
    size: u64,
    /// Base64. For a file, a checksum that is of no use here.
    payload: Option<String>,
}

impl SplitRecord {
    /// The place of a file, which has `size` bytes of contents.
    const FILE: u8 = 1;
    /// Bytes of the tar: headers and padding.
    const BYTES: u8 = 2;

    /// The next record of `split`; None at its end.
    fn next(split: &mut impl BufRead) -> std::io::Result<Option<SplitRecord>> {
        let mut line = Vec::new();
        split.take(MAX_RECORD).read_until(b'\n', &mut line)?;
        if line.is_empty() {
            return Ok(None);
        }
        if line.len() as u64 == MAX_RECORD {
            return Err(invalid("the tar-split has a record that is too long"));
        }
        Ok(Some(serde_json::from_slice(&line)?))
    }
}

/// A layer's tar, put together again while it is read.
pub struct Tar<'a> {
    split: BufReader<ZstdFrames<Cursor<Vec<u8>>>>,
    files: std::vec::IntoIter<PlannedFile>,
    objects: &'a ObjectStore,
    download: ZstdFrames<BufReader<Download<'a>>>,
    part: Part,
}

/// The part of the tar that is read now, with the bytes left of a file.
enum Part {
    Headers(Cursor<Vec<u8>>),
    Stored {
        contents: Opened,
        left: u64,
    },
    Downloaded {
        left: u64,
        hasher: Sha256,
        sha256: String,
    },
}

impl Read for Tar<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let n = match &mut self.part {
                Part::Headers(bytes) => bytes.read(buf)?,
                Part::Stored { contents, left } => read_file(contents, left, buf)?,
                Part::Downloaded { left, hasher, .. } => {
                    let n = read_file(&mut self.download, left, buf)?;
                    hasher.update(&buf[..n]);
                    n
                }
            };
            if n > 0 {
                return Ok(n);
            }
            let over = std::mem::replace(&mut self.part, Part::Headers(Cursor::default()));
            if let Part::Downloaded { hasher, sha256, .. } = over
                && hex(&hasher.finalize()) != sha256
            {
                return Err(invalid("a downloaded file does not match its sha256"));
            }
            match SplitRecord::next(&mut self.split)? {
                Some(record) => self.part = self.open_part(record)?,
                None => return Ok(0),
            }
        }
    }
}

impl Tar<'_> {
    fn open_part(&mut self, record: SplitRecord) -> std::io::Result<Part> {
        match record.kind {
            SplitRecord::BYTES => {
                let bytes = record.payload.as_deref().and_then(base64::decode);
                let bytes = bytes.ok_or_else(|| invalid("the tar-split has a bad record"))?;
                return Ok(Part::Headers(Cursor::new(bytes)));
            }
            // A directory, a link or an empty file.
            SplitRecord::FILE if record.size == 0 => return Ok(Part::Headers(Cursor::default())),
            SplitRecord::FILE => {}
            _ => return Err(invalid("the tar-split has an unknown record")),
        }
        let file = self
            .files
            .next()
            .filter(|f| f.size == record.size)
            .ok_or_else(|| invalid("the tar-split and the file list differ"))?;
        if file.missing {
            self.download.source_mut().get_mut().start(&file.at)?;
            return Ok(Part::Downloaded {
                left: file.size,
                hasher: Sha256::new(),
                sha256: file.key[..64].to_string(),
            });
        }
        let contents = self
            .objects
            .open(&file.key)
            .map_err(|e| std::io::Error::other(e.why))?;
        Ok(Part::Stored {
            contents,
            left: file.size,
        })
    }
}

/// Read a file that has `left` bytes to come: an error when it has fewer or more.
fn read_file(contents: &mut impl Read, left: &mut u64, buf: &mut [u8]) -> std::io::Result<usize> {
    if *left == 0 {
        return match contents.read(&mut [0; 1])? {
            0 => Ok(0),
            _ => Err(invalid("a file is longer than its size in the file list")),
        };
    }
    let most = usize::try_from(*left).map_or(buf.len(), |left| left.min(buf.len()));
    let n = contents.read(&mut buf[..most])?;
    if n == 0 {
        return Err(invalid("a file is shorter than its size in the file list"));
    }
    *left -= n as u64;
    Ok(n)
}

fn invalid(why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, why)
}

/// The packed contents of the missing files, from one range request after the other.
struct Download<'a> {
    open: &'a mut OpenRange<'a>,
    requests: std::vec::IntoIter<Range<u64>>,
    /// The answer to the last request, and the part of the blob that is left of it.
    body: Box<dyn Read + Send>,
    at: Range<u64>,
    /// Where the current file ends in the blob. Reads end there.
    stop: u64,
}

impl Download<'_> {
    /// Go to the file at `file`, behind the last one: the next reads give its bytes.
    fn start(&mut self, file: &Range<u64>) -> std::io::Result<()> {
        if file.start >= self.at.end {
            self.at = self
                .requests
                .next()
                .ok_or_else(|| invalid("no request covers a missing file"))?;
            self.body = (self.open)(&self.at).map_err(|e| std::io::Error::other(e.why))?;
        }
        // What lies between two files of one request is not needed.
        self.stop = file.start;
        std::io::copy(self, &mut std::io::sink())?;
        self.stop = file.end;
        Ok(())
    }
}

impl Read for Download<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.stop.saturating_sub(self.at.start);
        let most = usize::try_from(left).map_or(buf.len(), |left| left.min(buf.len()));
        if most == 0 {
            return Ok(0);
        }
        let n = self.body.read(&mut buf[..most])?;
        if n == 0 {
            return Err(invalid("the registry sent less than it was asked for"));
        }
        self.at.start += n as u64;
        // Read to its end, an answer leaves its connection to the next request.
        if self.at.is_empty() && self.body.read(&mut [0; 1])? != 0 {
            return Err(invalid("the registry sent more than it was asked for"));
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_ranges_share_a_request() {
        let ranges = [10..20, 20..30, 35..40, 46..50, 90..99];
        assert_eq!(join(ranges.iter(), 5), [10..40, 46..50, 90..99]);
        assert_eq!(join(ranges.iter(), 0), [10..30, 35..40, 46..50, 90..99]);
        assert!(join([].iter(), 5).is_empty());
    }

    #[test]
    fn reads_the_positions_of_the_lists() {
        assert_eq!(position("100:20:300:1"), Some(100..120));
        assert_eq!(position("100:20:300"), Some(100..120));
        for bad in [
            "",
            "100",
            "100:0:0",
            "-1:20:300",
            "a:b",
            "1:18446744073709551615",
        ] {
            assert_eq!(position(bad), None, "{bad:?}");
        }
    }

    /// The tar of a layer without files whose tar-split is `split`.
    fn tar_of(split: &str) -> std::io::Result<Vec<u8>> {
        let tmp = tempfile::tempdir().unwrap();
        let objects = ObjectStore::new(tmp.path().join("objects"), false).unwrap();
        let level = ruzstd::encoding::CompressionLevel::Fastest;
        let plan = Plan {
            files: Vec::new(),
            split: ruzstd::encoding::compress_to_vec(split.as_bytes(), level),
            requests: Vec::new(),
            bytes: 0,
        };
        let mut tar = Vec::new();
        plan.tar(&objects, &mut |_| panic!("nothing to download"))
            .read_to_end(&mut tar)?;
        Ok(tar)
    }

    #[test]
    fn a_huge_tar_split_record_is_not_read_into_memory() {
        let record = |payload: &str| format!(r#"{{"type":2,"payload":"{payload}"}}"#) + "\n";
        let small = record("AAAA");
        assert_eq!(tar_of(&small.repeat(3)).unwrap(), [0; 9]);
        let huge = record(&"A".repeat(MAX_RECORD as usize));
        let error = tar_of(&(small + &huge)).unwrap_err().to_string();
        assert!(error.contains("too long"), "{error}");
    }

    /// Positions and files from a manifest or list that is wrong: an error, never a panic.
    #[test]
    fn a_broken_layer_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let objects = ObjectStore::new(tmp.path().join("objects"), false).unwrap();
        let size = 1 << 20;
        let run = |size: u64, blob: Vec<u8>, list: Range<u64>, split: Range<u64>| {
            let bytes = |r: &Range<u64>| {
                let (from, to) = (r.start as usize, r.end as usize);
                blob.get(from..to.min(blob.len()))
                    .unwrap_or_default()
                    .to_vec()
            };
            let place = |r: &Range<u64>| format!("{}:{}:9:1", r.start, r.end - r.start);
            let layer = Descriptor {
                media_type: String::new(),
                digest: String::new(),
                size,
                platform: None,
                annotations: Some(crate::image::manifest::ChunkedAnnotations {
                    list_digest: Some(format!("sha256:{}", sha256_hex(&bytes(&list)))),
                    list_position: Some(place(&list)),
                    split_position: Some(place(&split)),
                }),
            };
            plan(&layer, &objects, &mut |r| {
                Ok(Box::new(Cursor::new(bytes(r))))
            })
            .map(|p| p.is_some())
            .map_err(|e| e.why)
        };
        let error = |r: std::result::Result<bool, String>, why: &str| {
            let said = r.expect_err(why);
            assert!(said.contains(why), "{said}");
        };
        // Behind the end of the blob, or cut short by the registry.
        error(run(size, vec![], size..size + 9, 0..1), "its lists are at");
        error(
            run(size, vec![0; 10], 0..5, 5..15),
            "sent 10 bytes of its 15",
        );
        error(run(size, vec![0; 10], 0..5, 5..10), "reading its file list");

        let listed_in = |size: u64, files: &str| {
            let split = b"split";
            let list = format!(
                r#"{{"entries":[{files}],"tarSplitDigest":"sha256:{}"}}"#,
                sha256_hex(split)
            );
            let mut blob = ruzstd::encoding::compress_to_vec(
                list.as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            );
            let end = blob.len() as u64;
            blob.extend(split);
            run(size, blob, 0..end, end..end + 5)
        };
        let listed = |files: &str| listed_in(size, files);
        assert_eq!(listed(""), Ok(true));
        let file = |digest: &str, from: u64, to: u64| {
            format!(
                r#"{{"type":"reg","size":1,"digest":"{digest}","offset":{from},"endOffset":{to}}}"#
            )
        };
        let good = format!("sha256:{}", "ab".repeat(32));
        assert_eq!(listed(&file(&good, 5, 9)), Ok(true));
        error(listed(&file("sha256:../../x", 5, 9)), "its file list has");
        error(listed(&file(&good, 9, 5)), "a file at 9..5");
        error(listed(&file(&good, 5, size + 1)), "a file at 5..");
        let overlap = [file(&good, 5, 9), file(&good, 8, 12)].join(",");
        error(listed(&overlap), "a file at 8..12");
        // More bytes to download than a u64 can count.
        assert_eq!(listed_in(u64::MAX, &file(&good, 0, u64::MAX)), Ok(false));
    }
}
