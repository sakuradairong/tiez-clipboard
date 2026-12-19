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

Key libraries include GPUI (Apache-2.0), gpui-component (Apache-2.0), SQLite and its
Rust bindings, Windows bindings, image codecs, OCR/QR libraries and the established
Minisign verifier. Their licenses are independent of TieZ's license. GPUI asset
licenses, when supplied in its crate archive, are included in the generated file.

The inherited base64-encoded update public key is preserved in
`assets/update-public-key.txt`. It is public information, not a license, private key
or evidence that this fork controls the corresponding signing key. Update install
policy remains disabled. No signer or publishing command is part of the local build.
