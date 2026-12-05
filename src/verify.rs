//! Read-only structural checks for finished, self-contained, unfragmented movies.
use mp4_atom::{
    Atom, Co64, Ctts, FourCC, Header, ReadFrom, Stco, Stsc, Stss, Stsz, StszSamples, Stts,
};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

/// Counts include every track and every indexed chunk, including empty chunks.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Number of track sample tables inspected.
    pub tracks: usize,
    /// Number of chunk offsets accounted for.
    pub chunks: usize,
    /// Number of samples assigned to those chunks.
    pub samples: u64,
}

struct BoxRef {
    kind: FourCC,
    body: Range<u64>,
}

fn children(reader: &mut (impl Read + Seek), parent: Range<u64>) -> io::Result<Vec<BoxRef>> {
    let mut result = Vec::new();
    let mut pos = parent.start;
    while pos < parent.end {
        reader.seek(SeekFrom::Start(pos))?;
        let header = Header::read_from(&mut reader.take(parent.end - pos)).map_err(invalid)?;
        let start = reader.stream_position()?;
        let size = header.size.map_or(parent.end - start, |size| size as u64);
        if size > parent.end - start {
            return Err(invalid(format!(
                "{} at {pos} extends outside its parent",
                header.kind
            )));
        }
        pos = start + size;
        result.push(BoxRef {
            kind: header.kind,
            body: start..pos,
        });
    }
    Ok(result)
}

fn optional<'a>(boxes: &'a [BoxRef], kind: &[u8; 4]) -> io::Result<Option<&'a BoxRef>> {
    let kind = FourCC::new(kind);
    let mut found = boxes.iter().filter(|b| b.kind == kind);
    let item = found.next();
    if found.next().is_some() {
        return Err(invalid(format!("duplicate {kind}")));
    }
    Ok(item)
}

fn one<'a>(boxes: &'a [BoxRef], kind: &[u8; 4]) -> io::Result<&'a BoxRef> {
    optional(boxes, kind)?.ok_or_else(|| invalid(format!("missing {}", FourCC::new(kind))))
}

// Count opaque sample entries by extent so private codecs need no decoder.
fn description_count(reader: &mut (impl Read + Seek), stsd: &BoxRef) -> io::Result<u32> {
    reader.seek(SeekFrom::Start(stsd.body.start))?;
    let mut header = [0; 8];
    reader
        .take(stsd.body.end - stsd.body.start)
        .read_exact(&mut header)
        .map_err(|e| invalid(format!("stsd header: {e}")))?;
    let declared = u32::from_be_bytes(header[4..].try_into().unwrap());
    let entries = children(reader, stsd.body.start + 8..stsd.body.end)
        .map_err(|e| invalid(format!("stsd entries: {e}")))?;
    if entries.len() != declared as usize {
        return Err(invalid(format!(
            "stsd declares {declared} entries but contains {}",
            entries.len()
        )));
    }
    Ok(declared)
}

fn check_count(name: &str, actual: u64, expected: u64) -> io::Result<()> {
    if actual != expected {
        return Err(invalid(format!(
            "{name} covers {actual} samples; stsz declares {expected}"
        )));
    }
    Ok(())
}

fn check_sample_tables(
    reader: &mut (impl Read + Seek),
    boxes: &[BoxRef],
    count: u64,
) -> io::Result<()> {
    let stts = table::<Stts>(reader, one(boxes, b"stts")?)?;
    check_count(
        "stts",
        stts.entries.iter().map(|r| u64::from(r.sample_count)).sum(),
        count,
    )?;
    if let Some(b) = optional(boxes, b"ctts")? {
        let ctts = table::<Ctts>(reader, b)?;
        check_count(
            "ctts",
            ctts.entries.iter().map(|r| u64::from(r.sample_count)).sum(),
            count,
        )?;
    }
    if let Some(b) = optional(boxes, b"stss")? {
        let mut previous = 0;
        for sample in table::<Stss>(reader, b)?.entries {
            if sample == 0 || u64::from(sample) > count {
                return Err(invalid(format!("stss sample {sample} outside 1..={count}")));
            }
            if sample <= previous {
                return Err(invalid(format!(
                    "stss sample {sample} after {previous} is not strictly increasing"
                )));
            }
            previous = sample;
        }
    }
    Ok(())
}

fn table<T: Atom>(reader: &mut (impl Read + Seek), b: &BoxRef) -> io::Result<T> {
    reader.seek(SeekFrom::Start(b.body.start))?;
    let mut bytes = Vec::new();
    reader
        .take(b.body.end - b.body.start)
        .read_to_end(&mut bytes)?;
    let mut body = bytes.as_slice();
    let table = T::decode_body(&mut body).map_err(|e| invalid(format!("{}: {e}", b.kind)))?;
    if !body.is_empty() {
        return Err(invalid(format!("trailing bytes in {}", b.kind)));
    }
    Ok(table)
}

#[derive(Debug)]
struct Chunk {
    start: u64,
    end: u64,
    track: usize,
    index: usize,
}

fn track_chunks(
    reader: &mut (impl Read + Seek),
    track: &BoxRef,
    number: usize,
    chunks: &mut Vec<Chunk>,
) -> io::Result<u64> {
    let mut boxes = children(reader, track.body.clone())?;
    for kind in [b"mdia", b"minf", b"stbl"] {
        boxes = children(reader, one(&boxes, kind)?.body.clone())?;
    }
    if boxes.iter().any(|b| b.kind == FourCC::new(b"stz2")) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "compact sample sizes (stz2)",
        ));
    }
    let sizes = table::<Stsz>(reader, one(&boxes, b"stsz")?)?.samples;
    let runs = table::<Stsc>(reader, one(&boxes, b"stsc")?)?.entries;
    let offsets = if boxes.iter().any(|b| b.kind == FourCC::new(b"co64")) {
        if boxes.iter().any(|b| b.kind == FourCC::new(b"stco")) {
            return Err(invalid("both co64 and stco"));
        }
        table::<Co64>(reader, one(&boxes, b"co64")?)?.entries
    } else {
        table::<Stco>(reader, one(&boxes, b"stco")?)?
            .entries
            .into_iter()
            .map(u64::from)
            .collect()
    };
    let descriptions = description_count(reader, one(&boxes, b"stsd")?)?;
    let mut previous = 0;
    for run in &runs {
        if run.first_chunk <= previous
            || run.first_chunk as usize > offsets.len()
            || run.samples_per_chunk == 0
        {
            return Err(invalid("invalid stsc run"));
        }
        if !(1..=descriptions).contains(&run.sample_description_index) {
            return Err(invalid(format!(
                "stsc run at chunk {} uses stsd index {} with {descriptions} entries",
                run.first_chunk, run.sample_description_index
            )));
        }
        previous = run.first_chunk;
    }
    if !offsets.is_empty() && runs.first().map(|r| r.first_chunk) != Some(1) {
        return Err(invalid("stsc does not map chunk 1"));
    }
    let count = match &sizes {
        StszSamples::Identical { count, .. } => *count as u64,
        StszSamples::Different { sizes } => sizes.len() as u64,
    };
    let mut sample = 0u64;
    let mut run = 0;
    for (i, start) in offsets.into_iter().enumerate() {
        let index = i + 1;
        if runs
            .get(run + 1)
            .is_some_and(|r| r.first_chunk as usize == index)
        {
            run += 1;
        }
        let n = u64::from(runs[run].samples_per_chunk);
        let next = sample + n;
        if next > count {
            return Err(invalid("stsc maps more samples than stsz contains"));
        }
        let bytes = match &sizes {
            StszSamples::Identical { size, .. } => n * u64::from(*size),
            StszSamples::Different { sizes } => sizes[sample as usize..next as usize]
                .iter()
                .map(|&s| u64::from(s))
                .sum(),
        };
        let end = start
            .checked_add(bytes)
            .ok_or_else(|| invalid("chunk end overflows"))?;
        chunks.push(Chunk {
            start,
            end,
            track: number,
            index,
        });
        sample = next;
    }
    if sample != count {
        return Err(invalid("stsz contains unmapped samples"));
    }
    check_sample_tables(reader, &boxes, count)?;
    Ok(count)
}

/// Check that all indexed chunks fit inside individual mdat payloads and no
/// nonempty chunks overlap. Check timing-table coverage, description references
/// and sync sample numbering. Opens the file read-only and skips media payloads.
/// A pass establishes byte-range consistency, not decodability or preservation
/// relative to a source. Fragmented movies and compact size tables are unsupported.
pub fn validate_output(path: impl AsRef<Path>) -> io::Result<Report> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let top = children(&mut reader, 0..size)?;
    let movie = children(&mut reader, one(&top, b"moov")?.body.clone())?;
    if top.iter().any(|b| b.kind == FourCC::new(b"moof"))
        || movie.iter().any(|b| b.kind == FourCC::new(b"mvex"))
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "fragmented movie",
        ));
    }
    let media: Vec<_> = top
        .iter()
        .filter(|b| b.kind == FourCC::new(b"mdat"))
        .map(|b| &b.body)
        .collect();
    if media.is_empty() {
        return Err(invalid("missing mdat"));
    }
    let mut chunks = Vec::new();
    let mut report = Report::default();
    for track in movie.iter().filter(|b| b.kind == FourCC::new(b"trak")) {
        report.tracks += 1;
        report.samples += track_chunks(&mut reader, track, report.tracks, &mut chunks)
            .map_err(|e| io::Error::new(e.kind(), format!("track {}: {e}", report.tracks)))?;
    }
    if report.tracks == 0 {
        return Err(invalid("missing trak"));
    }
    report.chunks = chunks.len();
    chunks.sort_unstable_by_key(|c| c.start);
    let mut previous: Option<&Chunk> = None;
    for c in &chunks {
        let i = media.partition_point(|m| m.start <= c.start);
        if i == 0 || c.end > media[i - 1].end {
            return Err(invalid(format!(
                "track {} chunk {} ({}..{}) outside mdat payload",
                c.track, c.index, c.start, c.end
            )));
        }
        if c.start == c.end {
            continue;
        }
        if let Some(p) = previous
            && c.start < p.end
        {
            return Err(invalid(format!(
                "track {} chunk {} overlaps track {} chunk {}",
                c.track, c.index, p.track, p.index
            )));
        }
        previous = Some(c);
    }
    Ok(report)
}
