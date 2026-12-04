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
