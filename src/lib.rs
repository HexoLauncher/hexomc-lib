pub mod assets;
pub mod auth;
pub mod browse;
pub mod download;
pub mod error;
pub mod install;
pub mod java;
pub mod launch;
pub mod modpack;
pub mod mods;
pub mod version;

pub use error::{HexoError, Result};

pub use version::manifest::{
    fetch_version_manifest, fetch_version_json,
    VersionEntry, VersionManifest, VersionJson,
};

pub use download::{download_file, download_file_with_progress, download_batch, DownloadTask};
pub use download::mirror::{
    candidate_urls, download_source, mirror_url, set_download_source, DownloadSource,
};

pub use install::vanilla::{install_vanilla, InstanceConfig, LoaderType, LibEntry, NativeEntry};
pub use install::arm64_mac::{ensure_arm64_lwjgl, is_arm64_mac, Arm64Fixes};
pub use install::fabric::{install_fabric, install_fabric_with_progress, get_fabric_loader_versions};
pub use install::forge::{install_forge, install_forge_with_progress, get_forge_versions};
pub use install::neoforge::{install_neoforge, install_neoforge_with_progress, get_neoforge_versions};

pub use install::loader::{
    LoaderInstaller, ProgressFn, no_progress,
    VanillaInstaller, FabricInstaller, ForgeInstaller, NeoForgeInstaller,
    create_loader, install_with_loader,
};

pub use java::detector::{find_java, probe_java, JavaInfo};
pub use java::scan::{
    java_search_paths, pick_java, probe_java_runtime, scan_java, JavaRuntime,
};
pub use java::installer::{
    download_java, download_java_with_progress, download_vendor_java_with_progress,
    list_java_releases, JavaRelease, JavaVendor,
};

pub use launch::launcher::{launch, launch_with_channel, launch_with_output, LaunchOptions};
pub use launch::crash::{analyze_crash, find_crash_files, CrashCause, CrashFiles};
pub use launch::output::{no_output, GameProcess, OutputFn, OutputKind, OutputLine};

pub use auth::microsoft::{
    AuthResult, DeviceCodeInfo, MicrosoftAuth, MsDeviceCodeResponse,
};
pub use auth::session::join_server;

pub use mods::detector::{
    detect_mods, jar_dependencies, read_mod_icon, read_mod_info, DependencyKind, JarDependencies,
    ModDependency, ModInfo, ModLoader,
};
pub use mods::dependencies::{
    inspect_mod_dependencies, DependencyProvider, DependencyStatus, ModDependencyEdge,
    ModDependencyReport,
};
pub use mods::curseforge::{
    curseforge_fingerprint, file_curseforge_fingerprint, CfFingerprintMatch, CurseForgeClient,
};
pub use mods::modrinth::{ModrinthClient, MrProject, MrVersion};
pub use mods::updater::{check_updates, update_mod, ModUpdate, UpdateSource};
pub use mods::resolve::{
    is_compatible, match_local, resolve_graph_with, scan_local_mods, sha256_file,
    DependencyRelation, LocalMatch, LocalMod, RemoteDependency, ResolvedMod,
};

pub use browse::{
    Browser, DescriptionFormat, GalleryImage, Platform, ProjectDetail, ProjectKind,
    ProjectLink, ProjectVersion, ReleaseType, RemoteFile, SearchHit, SearchPage, SearchQuery,
    SortBy, VersionFilter,
};

pub use modpack::{
    apply_online_modpack, detect_modpack_format, download_modpack_archive, identify_modpack,
    inspect_modpack, install_modpack, install_modpack_files, missing_modpack_files, modpack_file_sha1,
    modpack_game_matches, modpack_update_candidates, resolve_forge_version, update_modpack,
    update_modpack_files, DownloadedModpack, IdentifiedModpack, ManualDownload, ModpackFormat,
    ModpackInfo, ModpackInstallResult, ModpackPreview, ModpackUpdateCandidates, ModpackUpdateResult,
    OnlineModpack, PackGameInstall,
};
pub use modpack::mrpack::{install_mrpack, install_mrpack_files, read_mrpack_index, MrpackIndex};
pub use modpack::cfpack::{install_cfpack, install_cfpack_files, read_cf_manifest, CfManifest};
pub use modpack::hmclpack::{
    install_hmcl_pack, install_hmcl_pack_files, install_mcbbs_pack, install_mcbbs_pack_files,
    read_hmcl_pack, read_mcbbs_manifest, HmclManifest, HmclPack, HmclVersionJson, McbbsManifest,
};
pub use modpack::mmcpack::{
    install_mmc_pack, install_mmc_pack_files, read_mmc_pack, MmcComponent, MmcPack, MmcPackJson,
};
pub use modpack::ftbpack::{
    fetch_ftb_version_manifest, get_ftb_pack, install_ftb_pack, install_ftb_pack_files,
    FtbCurseForgeRef, FtbFile, FtbPack, FtbTarget, FtbVersion, FtbVersionManifest,
};
pub use modpack::atpack::{
    fetch_atlauncher_pack_config, get_atlauncher_pack_versions, install_atlauncher_pack,
    install_atlauncher_pack_files,
    AtPackConfig, AtPackVersion,
};

pub use assets::detector::{
    detect_resource_packs, detect_shader_packs, detect_maps, detect_servers, dir_size,
    read_world, GameMode, ResourcePack, ServerEntry, ShaderPack, WorldMap,
};
pub use assets::pack_meta::{
    active_resource_packs, active_shader_pack, read_resource_pack_meta, read_shader_pack_meta,
    ResourcePackMeta, ShaderPackMeta,
};
