# Repository Guide for Agents

- 默认中文，解释先简明；区分静态证据、编译证据和运行验收。
- 禁止测试、烟测和 SHA 校验；禁止调用、安装、更新、注册或启用 GitNexus，包括 hooks。
- 此阶段只允许源码/配置静态核对、正常编译和本地打包，不启动应用或安装器，不碰真实用户数据、服务、系统设置和私钥。
- 不修改 master 或来源分支，不推送、不创建 PR；本地提交用 Conventional Commits，并以命令级 `-c core.hooksPath=NUL` 禁用 hooks。

## Current architecture

Windows x64 application: `crates/tiez-gpui` (GPUI). Shared storage/native clipboard:
`crates/tiez-core`. Both are separate Cargo manifests/lockfiles; use Rust 1.100.1.
The legacy React/Tauri application and its npm/Vite build chain have been removed.
Shared icons, emoji data and the inherited public update key live in `assets/`.
Keep LICENSE and third-party notices. Do not recreate legacy-only frontend code.

Read CONTRIBUTING.md before changing build/release policy. Update CHANGELOG.md for
user/contributor-visible changes. Keep diffs focused and preserve existing Chinese text.

## Allowed build commands

```powershell
cargo +1.100.1 build --locked --release --target x86_64-pc-windows-msvc --manifest-path crates/tiez-gpui/Cargo.toml --bin tiez-gpui
./scripts/build-windows.ps1 -Package -MakeNsis 'C:\path\to\NSIS\makensis.exe'
```

The scripts do not execute tests or the generated executables. Build outputs stay
ignored in `artifacts/` and crate `target/` directories. Never commit databases,
logs, signing keys or generated executables. Use Git, rg and direct source reads.

## Compatibility and release boundaries

Preserve database schema/migrations, sensitive-tag rules, encrypted/backup formats,
positive/negative ID replacement semantics and event/sync updates. Resolve data
paths with shared startup logic. Hold instance guards before resolving storage,
and the resolved-directory file lock before Core::open / pending restore.
Tauri-compatible IPC windows plus mutexes block known legacy hosts in the same
Windows session. User-SID global guards exclude cooperating GPUI/installer hosts
across sessions; a read-only WTS admission check rejects an observed other session
for the current SID and fails closed on an unreliable result. Do not request
elevation, terminate processes, modify ACLs or make this a machine-wide user lock.
An observation cannot fence a future unmodified old host: multi-session legacy
and cross-user shared storage remain unsupported.

UI never directly calls Core. Host::publish only queues; ops serializes UI work;
transfer tasks also access Core on Tokio. Keep extension draining, Core draining,
the shared 8-second deadline and attempt validation for ordinary exit/update restart.
Do not cancel in-flight writes to make an installer run.

NSIS must keep an independent per-user product/directory, preserve the legacy
installation and all user data, and refuse live hosts without taskkill. Read
docs/GPUI-UPGRADE.md for inheritance, portable data and rollback limitations.
Both update-policy.json confirmations remain false until the responsible maintainer
confirms key ownership, release readiness and installer behavior. No production
signer, secrets or publish step may be introduced during this stage.

Historical stage reports document old paths; they are not current build instructions.
License supplements are exact name/version entries in third-party/licenses/catalog.json.
Preserve original notices and provenance. A generic MIT grant fragment does not
replace missing project-specific copyright; keep unresolved evidence visible.
