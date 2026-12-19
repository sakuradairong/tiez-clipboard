# Local license supplements

These files supplement the exact fourteen crate/version pairs listed in
`catalog.json`. They do **not** relabel every missing upstream file as recovered.
They are read into the installed `DEPENDENCY-LICENSES.txt`; the catalog is also
installed as `LICENSE-PROVENANCE.json`.

Sources were read locally from the Cargo registry cache
`index.crates.io-1949cf8c6b5b557f`. No network fetch, package execution, test or
digest validation was performed. `PACKAGE.txt` preserves each published
`[package]` block. `SOURCE-NOTICES.txt` preserves original source copyright/license
comment blocks and any README license section, with the original crate-relative
file and line. An `authors` field is an author attribution, **not** an invented
copyright statement.

- `rust-i18n-4.2.4/LICENSE` is the original MIT license including
  `Copyright (c) 2021 Longbridge`. The root package and both subcrates declare
  version 4.2.4 and the same VCS revision in their local `.cargo_vcs_info.json`;
  root path versus `crates/macro` / `crates/support` establishes the monorepo
  relationship. This is a textual provenance comparison, not a SHA check.
- `common/Apache-2.0.txt` is the unchanged standard legal text from
  `serde 1.0.230/LICENSE-APACHE`. The nine dual-licensed pairs explicitly offer
  Apache-2.0 in their exact-version manifests/headers/README; this distribution
  selects that branch and supplies those terms. This is **not** a claim to have
  recovered their own missing root LICENSE or to have ruled out an upstream
  NOTICE file. Original available copyright declarations remain alongside it.
- `common/BSL-1.0.txt` is the unchanged standard Boost Software License text from
  `error-code 3.4.0/LICENSE`, applicable to the exact clipboard-win version's
  explicit BSL-1.0 grant. Its binary-object-code exception is preserved. It is
  not represented as clipboard-win's missing original root file.
- `common/MIT-terms.txt` is the verbatim grant/disclaimer fragment starting at
  `Permission is hereby granted` from the local rust-i18n license. It deliberately
  does not attach Longbridge's copyright to SeaHash or Taffy. It supplies standard
  terms only and does **not** resolve their missing project-specific notices.

Unresolved: AccessKit 0.24.1 explicitly references `LICENSE.chromium` for Chromium
derived code; that file is absent from the exact local archive. Its 2018 Chromium
copyright and the kurbo/AccessKit declarations are preserved, but another random
Chromium BSD file is not substituted. SeaHash 4.1.0 and Taffy 0.16.1 still lack
their project-specific original copyright/license notice. The catalog also marks
which other root licenses/NOTICE evidence has not been recovered. These gaps
still block calling the package ready for public distribution.
