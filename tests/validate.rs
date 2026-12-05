use moover::verify::validate_output;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn atom(kind: &[u8; 4], body: Vec<u8>) -> Vec<u8> {
    [
        ((8 + body.len()) as u32).to_be_bytes().as_slice(),
        kind,
        &body,
    ]
    .concat()
}

fn words(data: &[u32]) -> Vec<u8> {
    data.iter().flat_map(|v| v.to_be_bytes()).collect()
}

// Two mdat payloads at 8..16 and 24..32. Track one changes from one
// sample per chunk to two. Track two uses a 64-bit chunk offset.
fn movie(second_offset: u64, sample_count: u32) -> Vec<u8> {
    fn track(offsets: Vec<u8>, runs: &[u32], sizes: &[u32]) -> Vec<u8> {
        let tables = [
            offsets,
            atom(b"stts", words(&[0, 1, sizes[2], 1])),
            atom(
                b"stsd",
                [words(&[0, 1]), atom(b"priv", vec![0; 8])].concat(),
            ),
            atom(b"stsc", words(runs)),
            atom(b"stsz", words(sizes)),
        ]
        .concat();
        atom(b"trak", atom(b"mdia", atom(b"minf", atom(b"stbl", tables))))
    }
    let a = track(
        atom(b"stco", words(&[0, 2, 8, 24])),
        &[0, 2, 1, 1, 1, 2, 2, 1],
        &[0, 2, sample_count],
    );
    let b = track(
        atom(
            b"co64",
            [words(&[0, 1]), second_offset.to_be_bytes().to_vec()].concat(),
        ),
        &[0, 1, 1, 1, 1],
        &[0, 0, 1, 4],
    );
    [
        atom(b"mdat", vec![0; 8]),
        atom(b"mdat", vec![0; 8]),
        atom(b"moov", [a, b].concat()),
    ]
    .concat()
}

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("moover-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn checks_ranges_across_tracks_and_accounts_for_every_sample() {
    let dir = Dir::new("ranges");
    let path = dir.0.join("movie.mov");
    fs::write(&path, movie(10, 3)).unwrap();
    let r = validate_output(&path).unwrap();
    assert_eq!((r.tracks, r.chunks, r.samples), (2, 3, 4));
    for (offset, count, reason) in [
        (9, 3, "overlaps"),
        (14, 3, "outside mdat"),
        (16, 3, "outside mdat"),
        (u64::MAX, 3, "overflows"),
        (10, 2, "more samples"),
        (10, 4, "unmapped"),
    ] {
        fs::write(&path, movie(offset, count)).unwrap();
        assert!(
            validate_output(&path)
                .unwrap_err()
                .to_string()
                .contains(reason)
        );
    }
    let mut fragmented = movie(10, 3);
    fragmented.extend(atom(b"moof", vec![]));
    fs::write(&path, fragmented).unwrap();
    assert_eq!(
        validate_output(&path).unwrap_err().kind(),
        std::io::ErrorKind::Unsupported
    );
}

#[test]
fn offset_corruption_in_a_decodable_movie() {
    let dir = Dir::new("offsets");
    let run = |cmd: &str, args: &[&str]| {
        assert!(
            Command::new(cmd)
                .args(args)
                .current_dir(&dir.0)
                .status()
                .unwrap()
                .success()
        );
    };
    run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=96x64:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine",
            "-t",
            "2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "source.mp4",
        ],
    );
    validate_output(dir.0.join("source.mp4")).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/breakstco.py");
    for (mode, delta, reason) in [
        ("shift", "300000", "outside mdat"),
        ("one", "8", "overlaps"),
    ] {
        run(
            "python3",
            &[
                script.to_str().unwrap(),
                "source.mp4",
                "bad.mp4",
                mode,
                delta,
            ],
        );
        let e = validate_output(dir.0.join("bad.mp4")).unwrap_err();
        assert!(e.to_string().contains(reason), "{e}");
    }
}

// Each tag is unique in this single-track ffmpeg fixture. Offsets below
// start at the FullBox version/flags, after its size and type.
fn body(bytes: &[u8], kind: &[u8; 4]) -> usize {
    let mut hits = bytes.windows(4).enumerate().filter(|(_, tag)| *tag == kind);
    let i = hits.next().unwrap().0;
    assert!(hits.next().is_none());
    i + 4
}

#[test]
fn timing_descriptions_and_sync_samples_in_real_movies() {
    let dir = Dir::new("tables");
    let generate = |name: &str, gop: &str, bframes: &str| {
        let path = dir.0.join(name);
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=96x64:rate=25:duration=2",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "1",
                    "-g",
                    gop,
                    "-sc_threshold",
                    "0",
                    "-bf",
                    bframes,
                    "-movflags",
                    "+negative_cts_offsets"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(validate_output(&path).unwrap().samples, 50);
        fs::read(path).unwrap()
    };
    let intra = generate("intra.mov", "1", "0");
    assert!(!intra.windows(4).any(|b| b == b"stss"));
    let src = generate("reordered.mp4", "10", "2");
    let ctts = body(&src, b"ctts");
    assert_eq!(src[ctts], 1);
    let n = u32::from_be_bytes(src[ctts + 4..ctts + 8].try_into().unwrap()) as usize;
    assert!((0..n).any(|i| src[ctts + 12 + 8 * i] & 0x80 != 0));
    let path = dir.0.join("candidate.mp4");
    for (kind, offset, value, reason) in [
        (b"stts", 8, 49, "stts covers 49 samples"),
        (b"ctts", 8, 51, "ctts covers"),
        (b"stsc", 16, 0, "stsd index 0"),
        (b"stsc", 16, 2, "stsd index 2"),
        (b"stsd", 4, 2, "declares 2"),
        (b"stss", 8, 0, "sample 0"),
        (b"stss", 8, 51, "sample 51"),
        (b"stss", 12, 1, "after 1"),
        (b"stss", 16, 2, "after 11"),
    ] {
        let mut bad = src.clone();
        let at = body(&src, kind) + offset;
        bad[at..at + 4].copy_from_slice(&u32::to_be_bytes(value));
        fs::write(&path, bad).unwrap();
        let error = validate_output(&path).unwrap_err().to_string();
        assert!(
            error.contains("track 1") && error.contains(reason),
            "{error}"
        );
    }
    // A private codec still supplies a usable description index.
    let mut unknown = src.clone();
    let entry_kind = body(&src, b"stsd") + 12;
    unknown[entry_kind..entry_kind + 4].copy_from_slice(b"priv");
    fs::write(&path, unknown).unwrap();
    validate_output(path).unwrap();
}
