# TieZ GPUI notices

TieZ and the retained first-party images, icons, emoji data and source remain under
the repository's GPL-3.0 license; the original LICENSE and its copyright notices are
preserved. Assets were relocated from the legacy frontend without relicensing them.
The original project and contributor history remain in Git.

The Windows package includes `DEPENDENCY-LICENSES.txt`, generated from the locked
Cargo dependency graph. It records package versions, declared licenses, repositories
and license/notice files supplied by each crate, including nested bundled assets.
It can include build-time dependencies; it is not a claim that every listed crate
is linked into the executable. Before external distribution, review entries whose
upstream crate lacks license text and supply any required notices and source offers.

The fourteen previously flagged exact versions now have reviewed local supplements
in `third-party/licenses/catalog.json`. Their standard terms, original published
author metadata, and available source copyright/license comments are included in
`DEPENDENCY-LICENSES.txt`; the catalog is installed as `LICENSE-PROVENANCE.json`.
The rust-i18n macro/support pair uses its original same-version monorepo-root MIT
license, including the Longbridge copyright. Nine dual-licensed packages select
their offered Apache-2.0 branch with locally sourced standard legal text; Boost
terms and the binary exception accompany clipboard-win. Common MIT terms alone
do not fill the missing SeaHash/Taffy project notices. AccessKit's referenced
Chromium license and other unavailable original root/NOTICE evidence remain open.
See the [local provenance notes](third-party/licenses/README.md) and
[follow-up report](docs/stage4-license-session-followup.md). No missing year,
copyright holder or project-specific license text has been invented.

The MQTT and WebSocket dependencies add three exact versions to the catalog.
`rumqttc 0.25.1` declares Apache-2.0. `pharos 0.5.3` and
`ws_stream_tungstenite 0.15.0` declare the Unlicense. The bundle preserves the
available package declarations and source notices alongside the standard terms.
The original project license files and any applicable upstream NOTICE still
need review before public distribution.

Key libraries include GPUI (Apache-2.0), gpui-component (Apache-2.0), SQLite and its
Rust bindings, Windows bindings, image codecs, OCR/QR libraries and the established
Minisign verifier. Their licenses are independent of TieZ's license. GPUI asset
licenses, when supplied in its crate archive, are included in the generated file.

The inherited base64-encoded update public key is preserved in
`assets/update-public-key.txt`. It is public information, not a license, private key
or evidence that this fork controls the corresponding signing key. Update install
policy remains disabled. No signer or publishing command is part of the local build.
