# moover

Editing an MP4 or MOV in place is mostly easy until you change the size of
something. `moov` sits in front of `mdat`, so growing a `udta` — adding a tag,
restoring an XMP `uuid` box — shifts every byte of media that follows it. The
sample tables are the file's only index into that media: `stco`/`co64` hold an
absolute file offset per chunk, and nothing inside `mdat` is self-describing.
Get the fixup wrong and the file still parses, still reports the right
duration, still lists the right streams — and decodes to garbage.

`moover` does the resize and the fixup, and carries across every box it does
not understand, byte for byte.

## Scope

- **MP4 and MOV are the same problem.** ISO BMFF is derived from QuickTime;
  the rewriter works on the box tree, not on semantics, so it covers `.mp4`,
  `.mov`, `.m4a`, `.m4v`, and the other ISO BMFF descendants (HEIF/HEIC/AVIF)
  for free. The handful of real differences — `meta` is a FullBox in ISO BMFF
  and a plain container in QuickTime, `ftyp` is optional in classic MOV — are
  a compatibility shim, not a fork.
- **Unknown boxes are cargo.** A vendor's private box, an Adobe XMP `uuid`, a
  box from a spec revision newer than this crate: all of it round-trips
  untouched. Only boxes this crate rewrites are re-encoded.
- **Not a muxer, not a demuxer.** No transcoding, no packet-level work. The
  media payload is moved, never rewritten.

## Layers

| | |
|---|---|
| `mp4-atom` (dependency) | the wire format: box headers, typed boxes, and `Any::Unknown(FourCC, Vec<u8>)` for everything else |
| `moover::tables` | the sample tables — `stsc`/`stco`/`co64`/`stsz`/`stts`/`stss` — as chunk offsets, byte extents and presentation times |
| `moover::rewrite` | resize a box, recompute the shift, patch every chunk offset, preserve every unknown box |
| `moover::verify` | re-parse the result and prove nothing was lost before anything is swapped into place |

## Prior art

Two crates each solve half of this and neither combines them:

- [`mp4-atom`](https://crates.io/crates/mp4-atom) is the right box layer and
  already preserves unknown atoms, but is deliberately semantics-free — it
  will happily write a file whose `stco` entries all point into the wrong
  place.
- [`mp4ameta`](https://crates.io/crates/mp4ameta) does implement chunk-offset
  fixup, but welded to an iTunes audio-tagging API whose modelled atom tree
  stops at `stsd → mp4a`: no `stss`, no `elst`, no `uuid`, no video sample
  entries, no sidecar tracks.

Outside Rust the same operation lives inside GPAC, Bento4, ExifTool and
mutagen — each time reimplemented, each time bound to its host tool.

## Status

Early. Nothing is stable.

## License

MIT OR Apache-2.0
