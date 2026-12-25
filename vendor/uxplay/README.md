# UxPlay AirPlay receiver library

`lib/` is the AirPlay receiver library of [UxPlay](https://github.com/FDH2/UxPlay)
v1.73.7 (commit df67c212a433cf6dda3676dd40c097900d24e645), GPL-3.0 (see `LICENSE`).
Its CMake files are removed; `build.rs` compiles it. tvctl's `airplay` module uses it
for discovery (Bonjour), pairing, FairPlay and the mirroring streams.

Local changes: none.
