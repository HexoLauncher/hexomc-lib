# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Overview

`hexomc-lib` is a Rust library (not a binary) providing the core of a Minecraft launcher: version manifest queries, vanilla/Fabric/Forge/NeoForge installation, game launching, Java detection/download, Microsoft authentication (Device Code Flow), mod detection + Modrinth/CurseForge lookup + auto-update, modpack installation (Modrinth `.mrpack`, CurseForge, HMCL/MCBBS, MultiMC/Prism, ATLauncher, FTB), and resource-pack/shader/map detection.

Write only English doc comments (`///`, `//!`) — no inline `//` comments and no Chinese in new code, including error and progress strings. All Rust sources (`src/`, `examples/`, `tests/`) are English-only; keep them that way. `README.md` is still Chinese by design.

## Commands

```bash
cargo build                       # build the library
cargo test --lib                  # unit tests only (offline)
cargo test --test integration     # integration tests (needs network)
cargo test -- --ignored           # network-gated unit tests marked #[ignore]
cargo test <name>                 # run a single test by name substring
cargo run --example launch_vanilla    # also: launch_fabric, launch_forge, launch_neoforge, launch_with_output
cargo run --example launch_modpack -- <pack.mrpack|pack.zip>   # install + launch a modpack
cargo clippy --all-targets        # lint
```

Integration tests (`tests/integration.rs`) are **not** `#[ignore]`d: they hit live Mojang/Fabric/Forge/NeoForge/ATLauncher/FTB APIs and run under plain `cargo test`, so use `cargo test --lib` offline. A few network unit tests in `version::manifest` are `#[ignore]`d and need `--ignored`. The examples are the primary end-to-end exercise of the install→launch pipeline and write to `./mc_data`. In CI, the ignored `install_and_launch` test (`tests/installation.rs`) installs and starts every version/loader from `.github/scripts/test_matrix.py` on Linux (Xvfb, window found with `xdotool`) and on Apple Silicon macOS (window found by owner PID through CoreGraphics, via `osascript`); set `MC_TEST_VERSION`, `MC_TEST_LOADER`, `MC_TEST_LOADER_VERSION` and `MC_TEST_DIR` to run it locally.

## Architecture

The public surface is re-exported flat from [src/lib.rs](src/lib.rs) — check it first to see what's stable API vs. internal. Modules:

- **`version`** — fetches and parses Mojang's version manifest and per-version JSON, including library/JVM rule evaluation (`check_library_rule`, `check_jvm_rule`).
- **`download`** — [src/download/downloader.rs](src/download/downloader.rs) is the shared download engine: `DownloadTask` (with optional SHA1 and SHA-256), `download_file` (retries, skips if all configured checksums match), and `download_batch` (concurrent via `futures::stream`). All installers route through this. [src/download/mirror.rs](src/download/mirror.rs) holds the process-wide `DownloadSource` (`set_download_source`): with BMCLAPI or a `DownloadSource::custom` mirror (same path layout as BMCLAPI), `download_file` and the metadata fetches (`mirror::get_json` / `get_text`, used by the version manifest, Fabric, Forge and NeoForge) try the mirrored URL first and fall back to the official one. New Mojang/loader fetches should go through those helpers.
- **`install`** — one module per loader (`vanilla`, `fabric`, `forge`, `neoforge`) plus `loader.rs`, the DI layer.
- **`launch`** — assembles classpath, extracts natives, substitutes `${placeholder}` args, writes a Java `@argfile`, and spawns the process.
- **`modpack`** — modpack installers built on top of `install` (see below).
- **`browse`** — `Browser` searches, lists versions, reads details and resolves download files for mods/resource packs/shaders/modpacks on Modrinth and CurseForge (API key via `with_curseforge_key`), plus ATLauncher/FTB modpacks from a locally searched catalog cached for 30 minutes. Output types serialize as camelCase.
- **`java`**, **`auth`**, **`mods`**, **`assets`** — supporting subsystems (Java detect/install — `java::scan::scan_java` probes every known install location and `find_java` is its synchronous shortcut —, Microsoft Device Code Flow, mod detection + Modrinth/CurseForge clients + updater + `mods::resolve` dependency resolution and local-mod matching, resource-pack/shader/map detection).

### The install pipeline (most important to understand)

Installation is built around the `LoaderInstaller` trait in [src/install/loader.rs](src/install/loader.rs) — a dependency-injection abstraction so callers only touch `&dyn LoaderInstaller`. Key rules baked into `install_with_loader`:

- **Vanilla's `install` is the full install.** Fabric/Forge/NeoForge installers only *overlay* on top of an already-installed vanilla instance; `install_with_loader` runs `VanillaInstaller` first for any non-vanilla loader.
- **`instance_name` is chosen by the caller, not derived from the version.** It names the `instance/{name}/` subdirectory and exists specifically so the same MC version with different loaders (e.g. `1.21.1-vanilla` vs `1.21.1-fabric`) don't collide. Every install/launch function threads this through.
- Progress is reported via `ProgressFn = Arc<dyn Fn(usize, usize, &str) + Send + Sync>` — cloneable across async boundaries. Use `no_progress()` when unneeded.

### Modpacks

Use `install_modpack_files`, `install_mrpack_files`, `install_cfpack_files`, `install_mmc_pack_files`, `install_atlauncher_pack_files`, or `install_ftb_pack_files` to import only pack contents. These APIs need no Java, create the game directory themselves, and never create `instance_config.json` or install Minecraft, libraries, assets, or the loader. Existing installers retain full installation behavior. Remote installers reuse the fetched manifest. All `info()` methods reject unsupported loaders, including NeoForge 1.20.1, before content installation. Returned Forge versions are bare; the public `resolve_forge_version` maps them to installer versions for a later `install_with_loader` call.

[src/modpack/mod.rs](src/modpack/mod.rs) holds the shared flow; each format module only parses its metadata into a `ModpackInfo` (MC version, `LoaderType`, bare loader version) and lists files:

- **`mrpack`** — Modrinth `.mrpack` (`modrinth.index.json`, `overrides/` then `client-overrides/`; files with client env `unsupported` are skipped).
- **`cfpack`** — CurseForge zip (`manifest.json` + overrides). Download URLs come from `CurseForgeClient::get_files`/`get_mods` (API key required); `classId` picks `mods`/`resourcepacks`/`shaderpacks`. Files with a null `downloadUrl` are returned as `ManualDownload`, never fetched via a CDN workaround.
- **`hmclpack`** — HMCL exports, read entirely from the archive (no downloads). HMCL format: `modpack.json` + `minecraft/pack.json` (version JSON; the loader comes from `patches`, falling back to `libraries` coordinates) and the rest of `minecraft/` as game files. MCBBS format: `mcbbs.packmeta` (`addons` give game/loader) + `overrides/`. `detect_modpack_format` checks `mcbbs.packmeta` before `manifest.json` but still picks CurseForge when that manifest lists files; MCBBS `curse` entries are reported in `skipped`.
- **`mmcpack`** — MultiMC / Prism Launcher instance exports, read entirely from the archive (no downloads). `mmc-pack.json` may sit at the root or inside one top-level folder (`find_root`); `detect_modpack_format` checks it last. The game and loader come from component uids (`net.minecraft`, `net.neoforged`, `net.minecraftforge`, `net.fabricmc.fabric-loader`; `version`, else `cachedVersion`), the name from `instance.cfg` (INI). Only the game dir is extracted (`minecraft/`, else `.minecraft/`); unknown components and `jarmods/` are reported in `skipped`, Quilt and Legacy Fabric return `UnsupportedLoader`.
- **`atpack`** — ATLauncher packs have no file format: `Configs.json` / `Configs.zip` are fetched from `download.nodecdn.net/containers/atl/packs/{safeName}/versions/{version}/`, the version list from `api.atlauncher.com/v1/pack/{safeName}`. That API is behind Cloudflare and returns 403 without a User-Agent. Files carry MD5 (checked after download, since `DownloadTask` verifies SHA1 and SHA-256, not MD5).
- **`ftbpack`** — FTB packs have no file format: metadata and version manifests come from `api.feed-the-beast.com/v1/modpacks/public/modpack/{packId}[/{versionId}]`. Installs client files at manifest paths, optionally including optional files. CurseForge references accept numeric or string IDs and are resolved through the supplied client; missing URLs or a missing client yield manual downloads. Entries without any download source are skipped. Pack names come from pack metadata, not the version manifest.

`install_pack_loader` reuses `install_with_loader`; for Forge/NeoForge it installs vanilla first so a `None` `java_path` can be resolved with `find_java(InstanceConfig.java_version)`. Modpacks give bare Forge versions (`47.2.0`), which are mapped to the MC-prefixed strings from `get_forge_versions`. Quilt, LegacyFabric and NeoForge 1.20.1 (old `forge` artifact) return `UnsupportedLoader`. Every pack-provided path goes through `safe_join` / zip `enclosed_name` so a pack can't write outside the instance. Results report `manual_downloads` and `skipped` (unsupported ATLauncher entry types or FTB entries without download sources) instead of failing.

### On-disk layout

`download_java` first reuses an existing executable under `java/{version}/jre`, before network access. `download_java_with_progress` accepts `ProgressFn`: the `Downloading Java` stage reports bytes (total zero means unknown; retries reset the count), while metadata, reuse, extraction, and completion stages report `(0, 0)`. The shared `download_file_with_progress` reports per-file bytes and retains checksum verification and retries; batch progress still counts files. Adoptium's package size is used when the download response omits its length. Temurin is tried first; when it has no build for the platform (Java 8 and 16 on Apple Silicon) Azul Zulu is used, with its SHA-256 from the package-details endpoint.

A launcher root (`base_dir`, e.g. `./mc_data`) contains shared `assets/` and `libraries/`, plus per-instance `instance/{instance_name}/`. Each instance dir holds `instance_config.json` (the serialized `InstanceConfig`: main class, `start_args` with placeholders, library/native lists, `assets_id`, `java_version`) and a `natives/` dir. `InstanceConfig::save`/`load` is the contract between the install and launch phases — launch reads this file, never the loader APIs.

On macOS arm64 builds, launch runs `ensure_arm64_lwjgl` (`install/arm64_mac.rs`) on the loaded config before extracting natives, because Mojang shipped only x86_64 macOS natives before 1.19. LWJGL 2 becomes 2.9.4-nightly-20150209 with arm64 LWJGL/jinput natives (≤ 1.12.2). LWJGL 3.1/3.2 becomes Mojang's 3.3.1 with `natives-macos-arm64` jars on the classpath (1.13 – 1.18.2), `java-objc-bridge` 1.0.0 (narrator, 1.12 – 1.18.2) becomes MinecraftMachina's Java 8 build of 1.1 (Mojang's 1.1 targets Java 11, which crashes 1.12.x / 1.13.x on Java 8) and JNA 4.x becomes 5.10.0. Missing jars are downloaded, duplicates dropped and the config saved. GLFW 3.4 errors on `glfwSetWindowIcon` on macOS, which aborts 1.13 – 1.17.1, so `patched_glfw` copies Mojang's 3.3.1 arm64 `libglfw.dylib` with that function turned into `ret`, ad-hoc re-signs it with `codesign`, and returns `-Dorg.lwjgl.glfw.libname` as an extra JVM arg. `natives/` is wiped and re-extracted on every launch.

### Launch specifics

[src/launch/launcher.rs](src/launch/launcher.rs) canonicalizes `base_dir` and strips the Windows `\\?\` extended-path prefix (Java can't parse it) and normalizes to forward slashes. Args are passed via a written `@argfile` to avoid OS command-length limits. Auth token/UUID/XUID on `LaunchOptions` are optional — absent means offline mode (`LaunchOptions::offline(...)`).

[src/launch/crash.rs](src/launch/crash.rs) is a pure pattern matcher: `analyze_crash(log, crash_report, jvm_report)` returns `CrashCause`s (Java version, memory, graphics driver, missing/incompatible/duplicate mods, Mixin, corrupted files, suspected mods, OpenJ9, native crash); `find_crash_files` picks the newest crash report and `hs_err_pid*.log` written since a given time.

All three entry points share `prepare_command` (builds the java `Command` without spawning): `launch` inherits stdio and returns `std::process::Child`; `launch_with_output` / `launch_with_channel` pipe stdout+stderr and return a `GameProcess` ([src/launch/output.rs](src/launch/output.rs)), which delivers `OutputLine { kind, line }` via an `OutputFn` callback or an unbounded channel. `GameProcess::wait` waits for the process *and* drains the reader tasks, so no line is lost.

## Error handling

All fallible functions return `Result<T> = std::result::Result<T, HexoError>`. `HexoError` ([src/error.rs](src/error.rs)) has `#[from]` conversions for reqwest/io/serde_json/zip, so use `?` freely. Prefer the specific variants (`ChecksumMismatch`, `VersionNotFound`, `JavaNotFound`, `ProcessorFailed`, etc.) over `HexoError::Other`.
