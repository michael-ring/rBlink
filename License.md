# License

rBlink's own source code is licensed under the Zero-Clause BSD license (0BSD).

Copyright (c) 2026 rBlink contributors

Permission to use, copy, modify, and/or distribute this software for any purpose
with or without fee is hereby granted.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH
REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY
AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM
LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR
OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR
PERFORMANCE OF THIS SOFTWARE.

## Third-party software

Dependencies retain their own licenses. The 0BSD license above does not
relicense third-party libraries, fonts, or external tools.

| Direct dependency | License alternatives |
|---|---|
| anyhow | MIT OR Apache-2.0 |
| directories | MIT OR Apache-2.0 |
| eframe | MIT OR Apache-2.0 |
| egui_extras | MIT OR Apache-2.0 |
| image | MIT OR Apache-2.0 |
| rfd | MIT |
| ring | Apache-2.0 AND ISC |
| rustls | Apache-2.0 OR ISC OR MIT |
| serde / serde_json | MIT OR Apache-2.0 |
| tempfile | MIT OR Apache-2.0 |
| ureq | MIT OR Apache-2.0 |
| walkdir | Unlicense OR MIT |
| whoami | Apache-2.0 OR BSL-1.0 OR MIT |

`Cargo.lock` records the resolved versions. The dependencies of all four
release targets were reviewed with `cargo metadata --filter-platform`: 314
distinct crates (runtime and build-time dependencies, no dev dependencies).

Almost all are available under MIT and/or Apache-2.0 (several also offer
Zlib, BSD-2-Clause, BSD-3-Clause, 0BSD or Unlicense as alternatives). Crates
whose license is not covered by an MIT/Apache-2.0 choice:

| License | Crates | Targets |
|---|---|---|
| Unicode-3.0 | `icu_*`, `zerovec`, `yoke`, `tinystr` and related ICU4X crates; `unicode-ident` (also MIT OR Apache-2.0) | all |
| Zlib | `foldhash`, `zlib-rs` | all |
| MPL-2.0 | `option-ext` (used unmodified) | all |
| ISC | `libloading`, `rustls-webpki`, `untrusted`; `ring` (Apache-2.0 AND ISC) | all |
| CDLA-Permissive-2.0 | `webpki-roots` (the Mozilla root certificates for HTTPS) | all |
| CC0-1.0 | `hexf-parse` | all |
| BSL-1.0 | `clipboard-win`, `error-code` | Windows |
| OFL-1.1 and Ubuntu-font-1.0 | fonts bundled by `epaint_default_fonts` | all |

Apache-2.0-only crates include `ab_glyph`, `glutin` and `gethostname`.

This summary is not a substitute for the license texts. The complete license,
copyright and notice texts of every crate in the release binaries, including
the fonts, are in `THIRD-PARTY-NOTICES.txt`, which ships in every release
archive. It is generated from `Cargo.lock` by `tools/third_party_notices.py`
(run by `build-all.sh`): it copies the license files each crate publishes, and
for crates that publish none it uses the standard text of a license they offer
(`tools/licenses/`) with the copyright holders from their `Cargo.toml`. Rerun
it after every change to `Cargo.lock`.

The external `rclone` and `createImageCache` executables are not bundled by
this project. If bundled later, include their licenses and required notices
separately.
