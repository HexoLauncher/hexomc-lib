use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use tokio::fs;

use crate::{
    download::{download_batch, download_file, verify_sha1, DownloadTask},
    error::{HexoError, Result},
    install::loader::{no_progress, ProgressFn},
    install::vanilla::{native_key_for_platform, InstanceConfig, LibEntry, LoaderType, NativeEntry},
    version::manifest::{check_library_rule, fetch_version_manifest, Rule},
};

const FORGE_META_URL: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json";
const FORGE_MAVEN_BASE: &str =
    "https://maven.minecraftforge.net/net/minecraftforge/forge";

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeInstallProfile {
    pub libraries: Vec<ForgeLibrary>,
    pub processors: Vec<ForgeProcessor>,
    pub data: HashMap<String, ForgeDataEntry>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeLibrary {
    pub name: String,
    pub downloads: ForgeLibraryDownloads,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeLibraryDownloads {
    pub artifact: ForgeArtifact,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeArtifact {
    pub path: String,
    pub sha1: String,
    pub url: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeProcessor {
    pub jar: String,
    pub classpath: Vec<String>,
    pub args: Vec<String>,
    pub sides: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeDataEntry {
    pub client: String,
    pub server: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ForgeVersionJson {
    #[serde(rename = "mainClass")]
    pub main_class: String,
    pub libraries: Vec<ForgeLibrary>,
    #[serde(default)]
    pub arguments: ForgeVersionArgs,
    #[serde(rename = "minecraftArguments")]
    pub minecraft_arguments: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize, Clone)]
pub struct ForgeVersionArgs {
    pub jvm: Option<Vec<String>>,
    pub game: Option<Vec<String>>,
}

/// Old installer `install_profile.json` (pre-1.13): no processors,
/// made of an `install` and a `versionInfo` block.
#[derive(Debug, Deserialize)]
pub struct LegacyInstallProfile {
    pub install: LegacyInstall,
    #[serde(rename = "versionInfo")]
    pub version_info: LegacyVersionInfo,
}

#[derive(Debug, Deserialize)]
pub struct LegacyInstall {
    /// Maven name of the forge universal jar.
    pub path: String,
    /// Universal jar's filename inside the installer zip.
    #[serde(rename = "filePath")]
    pub file_path: String,
}

#[derive(Debug, Deserialize)]
pub struct LegacyVersionInfo {
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(rename = "minecraftArguments")]
    pub minecraft_arguments: String,
    pub libraries: Vec<LegacyLibrary>,
}

#[derive(Debug, Deserialize)]
pub struct LegacyLibrary {
    pub name: String,
    /// Download from this maven if present, otherwise from Mojang libraries.
    #[serde(default)]
    pub url: Option<String>,
    /// Whether the client needs it (None = required).
    #[serde(default)]
    pub clientreq: Option<bool>,
    #[serde(default)]
    pub rules: Option<Vec<Rule>>,
    #[serde(default)]
    pub natives: Option<HashMap<String, String>>,
}

/// Available Forge versions for the given MC version.
pub async fn get_forge_versions(mc_version: &str) -> Result<Vec<String>> {
    let data: HashMap<String, Vec<String>> =
        crate::download::mirror::get_json(&reqwest::Client::new(), FORGE_META_URL).await?;

    Ok(data.get(mc_version).cloned().unwrap_or_default())
}

/// Install Forge. `forge_version` = None uses the newest version.
pub async fn install_forge(
    mc_version: &str,
    forge_version: Option<&str>,
    instance_name: &str,
    java_path: &Path,
    base_dir: &Path,
) -> Result<()> {
    install_forge_with_progress(
        mc_version,
        forge_version,
        instance_name,
        java_path,
        base_dir,
        no_progress(),
    )
    .await
}

/// [`install_forge`] that reports each stage through `progress`.
pub async fn install_forge_with_progress(
    mc_version: &str,
    forge_version: Option<&str>,
    instance_name: &str,
    java_path: &Path,
    base_dir: &Path,
    progress: ProgressFn,
) -> Result<()> {
    let forge_ver = match forge_version {
        Some(v) => v.to_string(),
        None => get_forge_versions(mc_version)
            .await?
            .into_iter()
            .last()
            .ok_or_else(|| HexoError::VersionNotFound(format!("Forge for {}", mc_version)))?,
    };

    // Version strings already include the mc prefix (e.g. "1.7.10-10.13.4.1614-1.7.10").
    let installer_url = format!(
        "{}/{}/forge-{}-installer.jar",
        FORGE_MAVEN_BASE, forge_ver, forge_ver
    );

    install_forge_like(
        mc_version,
        &forge_ver,
        &installer_url,
        instance_name,
        java_path,
        base_dir,
        LoaderType::Forge,
        progress,
    )
    .await
}


#[allow(clippy::too_many_arguments)]
pub async fn install_forge_like(
    mc_version: &str,
    loader_version: &str,
    installer_url: &str,
    instance_name: &str,
    java_path: &Path,
    base_dir: &Path,
    loader_type: LoaderType,
    progress: ProgressFn,
) -> Result<()> {
    let label = loader_label(&loader_type);
    let instance_dir = base_dir.join("instance").join(instance_name);
    let lib_dir = base_dir.join("libraries");
    let temp_dir = base_dir.join("temp").join(loader_version);
    fs::create_dir_all(&temp_dir).await?;

    progress(0, 4, &format!("downloading {label} installer"));
    let installer_path = installer_cache_path(base_dir, installer_url);
    let mut task = DownloadTask::new(installer_url, &installer_path);
    if let Some(sha1) = fetch_maven_sha1(installer_url).await {
        task = task.with_sha1(sha1);
    }
    let download = download_file(&task).await;
    if loader_type == LoaderType::Forge && matches!(&download, Err(HexoError::Network(error))
        if error.status() == Some(reqwest::StatusCode::NOT_FOUND))
    {
        if let Some(classifier) = super::forge_jarmod::classifier(mc_version) {
            let _ = fs::remove_dir_all(&temp_dir).await;
            return super::forge_jarmod::install(mc_version, loader_version, classifier, instance_name, base_dir).await;
        }
    }
    download?;

    // Detect installer format: pre-1.13 has no processors and uses install + versionInfo.
    let profile_value: serde_json::Value =
        read_json_from_zip(&installer_path, "install_profile.json").await?;
    if profile_value.get("versionInfo").is_some() {
        progress(1, 4, &format!("downloading {label} libraries"));
        let legacy: LegacyInstallProfile = serde_json::from_value(profile_value)?;
        let result =
            install_forge_legacy(&installer_path, &legacy, instance_name, base_dir).await;
        let _ = fs::remove_dir_all(&temp_dir).await;
        return result;
    }
    let profile_key = sha1_hex(profile_value.to_string().as_bytes());
    let install_profile: ForgeInstallProfile = serde_json::from_value(profile_value)?;
    let result = install_forge_modern(
        &installer_path,
        &install_profile,
        &profile_key,
        &instance_dir,
        &lib_dir,
        java_path,
        &temp_dir,
        loader_type,
        progress,
    )
    .await;
    let _ = fs::remove_dir_all(&temp_dir).await;
    result
}

fn loader_label(loader_type: &LoaderType) -> &'static str {
    match loader_type {
        LoaderType::NeoForge => "NeoForge",
        _ => "Forge",
    }
}

/// Installers are kept between installs so a repair does not download them again.
fn installer_cache_path(base_dir: &Path, installer_url: &str) -> PathBuf {
    let name = installer_url
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty() && !name.contains(['\\', ':']))
        .unwrap_or("installer.jar");
    base_dir.join("cache").join("loader-installers").join(name)
}

async fn fetch_maven_sha1(url: &str) -> Option<String> {
    let text = crate::download::mirror::get_text(&reqwest::Client::new(), &format!("{url}.sha1"))
        .await
        .ok()?;
    let sha1 = text.split_whitespace().next()?.to_ascii_lowercase();
    (sha1.len() == 40 && sha1.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha1)
}

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    hex::encode(Sha1::digest(bytes))
}

#[allow(clippy::too_many_arguments)]
async fn install_forge_modern(
    installer_path: &Path,
    install_profile: &ForgeInstallProfile,
    profile_key: &str,
    instance_dir: &Path,
    lib_dir: &Path,
    java_path: &Path,
    temp_dir: &Path,
    loader_type: LoaderType,
    progress: ProgressFn,
) -> Result<()> {
    let label = loader_label(&loader_type);
    let mut config = InstanceConfig::load(instance_dir).await?;
    progress(1, 4, &format!("downloading {label} libraries"));
    prepare_forge_libraries(installer_path, &install_profile.libraries, lib_dir, false).await?;

    let client_processors: Vec<&ForgeProcessor> = install_profile
        .processors
        .iter()
        .filter(|processor| {
            processor.sides.as_ref().is_none_or(|sides| sides.iter().any(|side| side == "client"))
        })
        .collect();
    let marker = processor_marker_path(lib_dir, profile_key);
    if !client_processors.is_empty() && !processor_outputs_intact(&marker).await {
        progress(2, 4, &format!("running {label} processors"));
        let lzma_path = temp_dir.join("client.lzma");
        extract_file_from_zip(installer_path, "data/client.lzma", &lzma_path).await?;
        let mc_jar = instance_dir.join(format!("{}.jar", config.version_id));
        if client_processors
            .iter()
            .any(|processor| processor.args.windows(2).any(|args| args == ["--task", "DEOBF_REALMS"]))
        {
            let manifest = fetch_version_manifest().await?;
            let version = manifest
                .versions
                .iter()
                .find(|version| version.id == config.version_id)
                .ok_or_else(|| HexoError::VersionNotFound(config.version_id.clone()))?;
            let metadata = DownloadTask::new(&version.url, mc_jar.with_extension("json"))
                .with_sha1(&version.sha1);
            download_file(&metadata).await?;
        }
        let total = client_processors.len();
        let message = format!("running {label} processors");
        run_processors(
            &client_processors,
            &install_profile.data,
            installer_path,
            &lzma_path,
            &mc_jar,
            lib_dir,
            java_path,
            temp_dir,
            |done| progress(done, total, &message),
        )
        .await?;
        write_processor_marker(&marker, &install_profile.data, lib_dir).await?;
    }

    progress(3, 4, &format!("finalizing {label}"));
    let version_json: ForgeVersionJson =
        read_json_from_zip(installer_path, "version.json").await?;

    let mut new_lib_entries =
        prepare_forge_libraries(installer_path, &version_json.libraries, lib_dir, true).await?;

    if let Some(arguments) = &version_json.minecraft_arguments {
        config.start_args = arguments.split_whitespace().map(str::to_owned).collect();
    } else {
        merge_forge_arguments(&mut config.start_args, &version_json.arguments);
    }
    config.main_class = version_json.main_class;
    config.loader_type = loader_type;
    new_lib_entries.append(&mut config.lib_list);
    config.lib_list = new_lib_entries;
    prepare_forge_compatibility(&mut config, lib_dir, instance_dir).await?;
    config.save(instance_dir).await
}

/// Files the processors generated, recorded after a successful run so a repair can skip them.
#[derive(Debug, Default, Serialize, Deserialize)]
struct ProcessorMarker {
    files: Vec<(PathBuf, String)>,
}

fn processor_marker_path(lib_dir: &Path, profile_key: &str) -> PathBuf {
    lib_dir.join(".processed").join(format!("{profile_key}.json"))
}

async fn processor_outputs_intact(marker: &Path) -> bool {
    let Ok(text) = fs::read_to_string(marker).await else {
        return false;
    };
    let Ok(marker) = serde_json::from_str::<ProcessorMarker>(&text) else {
        return false;
    };
    if marker.files.is_empty() {
        return false;
    }
    for (path, sha1) in &marker.files {
        if !verify_sha1(path, sha1).await {
            return false;
        }
    }
    true
}

async fn write_processor_marker(
    marker: &Path,
    data: &HashMap<String, ForgeDataEntry>,
    lib_dir: &Path,
) -> Result<()> {
    let mut files = Vec::new();
    for entry in data.values() {
        let Some(name) = entry.client.strip_prefix('[').and_then(|v| v.strip_suffix(']')) else {
            continue;
        };
        let path = resolve_maven_path(lib_dir, name);
        if let Ok(bytes) = fs::read(&path).await {
            files.push((path, sha1_hex(&bytes)));
        }
    }
    files.sort();
    if let Some(parent) = marker.parent() {
        fs::create_dir_all(parent).await?;
    }
    fs::write(marker, serde_json::to_vec(&ProcessorMarker { files })?).await?;
    Ok(())
}

/// Prepare verified compatibility files for Forge builds with older runtime dependencies.
pub(crate) async fn prepare_forge_compatibility(
    config: &mut InstanceConfig,
    lib_dir: &Path,
    instance_dir: &Path,
) -> Result<()> {
    if config.loader_type != LoaderType::Forge {
        return Ok(());
    }

    let replacement = match config.version_id.as_str() {
        "1.16.3" | "1.16.4" => Some((
            if config.version_id == "1.16.3" {
                "cpw.mods:modlauncher:8.0.6"
            } else {
                "cpw.mods:modlauncher:8.0.9"
            },
            "cpw.mods:modlauncher:8.1.3",
            "6d0bfd78e025a87d43985e30907aa9ecbc51b2d6",
        )),
        _ => None,
    };
    if let Some((old_name, name, sha1)) = replacement {
        if let Some(entry) = config.lib_list.iter_mut().find(|entry| entry.name == old_name) {
            let path = resolve_maven_path(lib_dir, name);
            let url = format!("https://maven.minecraftforge.net/{}", maven_relative_path(name));
            download_file(&DownloadTask::new(url, &path).with_sha1(sha1)).await?;
            *entry = LibEntry {
                name: name.into(),
                path,
                sha1: sha1.into(),
            };
        }
    }

    let (url, relative_path, sha1) = match config.version_id.as_str() {
        "1.5.2" => (
            "https://files.prismlauncher.org/fmllibs/deobfuscation_data_1.5.2.zip",
            ".minecraft/lib/deobfuscation_data_1.5.2.zip",
            "446e55cd986582c70fcf12cb27bc00114c5adfd9",
        ),
        "1.7.2" => (
            "https://maven.minecraftforge.net/net/minecraftforge/lex/legacyjavafixer/1.0/legacyjavafixer-1.0.jar",
            ".minecraft/mods/legacyjavafixer-1.0.jar",
            "a11b502bef19f49bfc199722b94da5f3d7b470a8",
        ),
        _ => return Ok(()),
    };
    download_file(&DownloadTask::new(url, instance_dir.join(relative_path)).with_sha1(sha1)).await
}

fn merge_forge_arguments(start_args: &mut Vec<String>, arguments: &ForgeVersionArgs) {
    if let Some(jvm_args) = &arguments.jvm {
        let cp_pos = start_args
            .iter()
            .position(|a| a == "-cp")
            .unwrap_or(0);
        for (i, arg) in jvm_args.iter().enumerate() {
            start_args.insert(cp_pos + i, arg.clone());
        }
    }

    if let Some(game_args) = &arguments.game {
        if let Some(mc_pos) = start_args.iter().position(|a| a == "${mainClass}") {
            for (i, arg) in game_args.iter().enumerate() {
                start_args.insert(mc_pos + 1 + i, arg.clone());
            }
        }
    }
}

/// Empty URLs identify embedded or processor-generated artifacts, not optional libraries.
async fn prepare_forge_libraries(
    installer_path: &Path,
    libraries: &[ForgeLibrary],
    lib_dir: &Path,
    require_files: bool,
) -> Result<Vec<LibEntry>> {
    let mut tasks = Vec::new();
    let mut entries = Vec::new();
    for library in libraries {
        let artifact = &library.downloads.artifact;
        let path = lib_dir.join(&artifact.path);
        if artifact.url.is_empty() {
            let embedded_name = format!("maven/{}", artifact.path);
            let extracted = extract_optional_file_from_zip(installer_path, &embedded_name, &path).await?;
            if !extracted && !require_files {
                continue;
            }
            if !extracted && !path.is_file() {
                return Err(HexoError::Other(format!(
                    "Forge library {} is missing: neither embedded entry {} in {} nor generated file {} exists",
                    library.name, embedded_name, installer_path.display(), path.display(),
                )));
            }
            if !artifact.sha1.is_empty() && !verify_sha1(&path, &artifact.sha1).await {
                return Err(HexoError::ChecksumMismatch { path: path.display().to_string() });
            }
        } else {
            let mut task = DownloadTask::new(&artifact.url, &path);
            if !artifact.sha1.is_empty() {
                task = task.with_sha1(&artifact.sha1);
            }
            tasks.push(task);
        }
        entries.push(LibEntry {
            name: library.name.clone(),
            path,
            sha1: artifact.sha1.clone(),
        });
    }
    download_batch(tasks, 8, |_, _| {}).await?;
    Ok(entries)
}

/// Legacy Forge install (pre-1.13): no processors. Extract the universal jar,
/// download the libraries, then overlay mainClass / args / libs onto the
/// already-installed vanilla instance config.
async fn install_forge_legacy(
    installer_path: &Path,
    profile: &LegacyInstallProfile,
    instance_name: &str,
    base_dir: &Path,
) -> Result<()> {
    let instance_dir = base_dir.join("instance").join(instance_name);
    let lib_dir = base_dir.join("libraries");

    // Extract the forge universal jar from the installer into its maven path.
    let universal_dest = resolve_maven_path(&lib_dir, &profile.install.path);
    if let Some(parent) = universal_dest.parent() {
        fs::create_dir_all(parent).await?;
    }
    extract_file_from_zip(installer_path, &profile.install.file_path, &universal_dest).await?;

    let (lib_tasks, mut new_lib_entries, new_native_entries) = legacy_library_downloads(
        profile,
        &lib_dir,
        native_key_for_platform(),
    );
    download_batch(lib_tasks, 8, |_, _| {}).await?;

    let mut config = InstanceConfig::load(&instance_dir).await?;
    config.main_class = profile.version_info.main_class.clone();
    config.loader_type = LoaderType::Forge;
    // Old game args are a single string; replace vanilla's game args outright.
    config.start_args = profile
        .version_info
        .minecraft_arguments
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    // Prepend new libs (launchwrapper / forge must load before vanilla libs).
    new_lib_entries.append(&mut config.lib_list);
    config.lib_list = new_lib_entries;
    config.natives.extend(new_native_entries);
    prepare_forge_compatibility(&mut config, &lib_dir, &instance_dir).await?;
    config.save(&instance_dir).await?;

    Ok(())
}

fn legacy_library_downloads(
    profile: &LegacyInstallProfile,
    lib_dir: &Path,
    native_os: &str,
) -> (Vec<DownloadTask>, Vec<LibEntry>, Vec<NativeEntry>) {
    let mut tasks = Vec::new();
    let mut libraries = Vec::new();
    let mut natives = Vec::new();
    for lib in &profile.version_info.libraries {
        if lib.clientreq == Some(false)
            || lib.rules.as_ref().is_some_and(|rules| !check_library_rule(rules))
        {
            continue;
        }
        let coordinate = if let Some(classifiers) = &lib.natives {
            let Some(classifier) = classifiers.get(native_os) else {
                continue;
            };
            let arch = if cfg!(target_pointer_width = "64") { "64" } else { "32" };
            format!("{}:{}", lib.name, classifier.replace("${arch}", arch))
        } else {
            lib.name.clone()
        };
        let path = resolve_maven_path(lib_dir, &coordinate);
        if lib.natives.is_some() {
            natives.push(NativeEntry {
                name: lib.name.clone(),
                path: path.clone(),
                sha1: String::new(),
            });
        } else {
            libraries.push(LibEntry {
                name: lib.name.clone(),
                path: path.clone(),
                sha1: String::new(),
            });
            if lib.name == profile.install.path {
                continue;
            }
        }
        let base = lib
            .url
            .as_deref()
            .unwrap_or("https://libraries.minecraft.net/");
        let sep = if base.ends_with('/') { "" } else { "/" };
        let url = format!("{}{}{}", base, sep, maven_relative_path(&coordinate));
        tasks.push(DownloadTask::new(url, path));
    }
    (tasks, libraries, natives)
}

#[allow(clippy::too_many_arguments)]
async fn run_processors(
    processors: &[&ForgeProcessor],
    data: &HashMap<String, ForgeDataEntry>,
    installer_path: &Path,
    lzma_path: &Path,
    mc_jar: &Path,
    lib_dir: &Path,
    java_path: &Path,
    temp_dir: &Path,
    progress: impl Fn(usize),
) -> Result<()> {
    let mut rargs: HashMap<String, String> = HashMap::new();

    for (key, entry) in data {
        let value = &entry.client;
        let resolved = if value.starts_with('[') && value.ends_with(']') {
            path_str(&resolve_maven_path(lib_dir, &value[1..value.len() - 1]))
        } else {
            value.clone()
        };
        rargs.insert(format!("{{{}}}", key), resolved);
    }

    // Insert hardcoded values after the data loop so they aren't overwritten by a
    // same-named key in data (e.g. NeoForge's BINPATCH is "/data/client.lzma" in data).
    rargs.insert("{INSTALLER}".to_string(), path_str(installer_path));
    rargs.insert("{ROOT}".to_string(), path_str(temp_dir));
    rargs.insert("{SIDE}".to_string(), "client".to_string());
    rargs.insert("{MINECRAFT_JAR}".to_string(), path_str(mc_jar));
    rargs.insert("{BINPATCH}".to_string(), path_str(lzma_path));

    for (index, proc) in processors.iter().enumerate() {
        progress(index);
        let proc_jar = resolve_maven_path_from_name(lib_dir, &proc.jar)?;
        let main_class = get_jar_main_class(&proc_jar)?;

        let mut classpath = proc
            .classpath
            .iter()
            .map(|n| resolve_maven_path_from_name(lib_dir, n).map(|p| path_str(&p)))
            .collect::<Result<Vec<_>>>()?;
        classpath.push(path_str(&proc_jar));

        let cp_sep = classpath_separator();
        let cp = classpath.join(cp_sep);

        let resolved_args: Vec<String> = proc
            .args
            .iter()
            .map(|arg| {
                if arg.starts_with('[') && arg.ends_with(']') {
                    let name = &arg[1..arg.len() - 1];
                    path_str(&resolve_maven_path(lib_dir, name))
                } else {
                    let mut s = arg.clone();
                    for (k, v) in &rargs {
                        s = s.replace(k.as_str(), v.as_str());
                    }
                    s
                }
            })
            .collect();

        let mut command = std::process::Command::new(java_path);
        command
            .args(["-cp", &cp, &main_class])
            .args(&resolved_args)
            .stdin(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = tokio::task::spawn_blocking(move || command.output())
            .await
            .map_err(|e| HexoError::ProcessorFailed(e.to_string()))?
            .map_err(|e| HexoError::ProcessorFailed(e.to_string()))?;

        if !output.status.success() {
            return Err(HexoError::ProcessorFailed(format!(
                "processor {} exited with a non-zero status\n{}",
                proc.jar,
                output_tail(&output.stdout, &output.stderr, 20)
            )));
        }
    }
    progress(processors.len());

    Ok(())
}

fn output_tail(stdout: &[u8], stderr: &[u8], lines: usize) -> String {
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    let kept: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    kept[kept.len().saturating_sub(lines)..].join("\n")
}

async fn read_json_from_zip<T: serde::de::DeserializeOwned + Send + 'static>(
    zip_path: &Path,
    entry_name: &str,
) -> Result<T> {
    let zip_path = zip_path.to_owned();
    let entry_name = entry_name.to_owned();
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&zip_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        let entry = archive.by_name(&entry_name)?;
        let value: T = serde_json::from_reader(entry)?;
        Ok(value)
    })
    .await
    .map_err(|e| HexoError::Other(e.to_string()))?
}

async fn extract_file_from_zip(
    zip_path: &Path,
    entry_name: &str,
    out_path: &Path,
) -> Result<()> {
    if !extract_optional_file_from_zip(zip_path, entry_name, out_path).await? {
        return Err(HexoError::Other(format!(
            "Missing ZIP entry {entry_name} in {}", zip_path.display(),
        )));
    }
    Ok(())
}

async fn extract_optional_file_from_zip(
    zip_path: &Path,
    entry_name: &str,
    out_path: &Path,
) -> Result<bool> {
    let zip_path = zip_path.to_owned();
    let entry_name = entry_name.to_owned();
    let out_path = out_path.to_owned();
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&zip_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        let mut entry = match archive.by_name(&entry_name) {
            Ok(entry) => entry,
            Err(zip::result::ZipError::FileNotFound) => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&out_path)?;
        std::io::copy(&mut entry, &mut out)?;
        Ok(true)
    })
    .await
    .map_err(|e| HexoError::Other(e.to_string()))?
}

/// Resolve `group:artifact:version[:classifier][@ext]` to a path under `lib_dir`.
fn resolve_maven_path(lib_dir: &Path, name: &str) -> PathBuf {
    let (base, ext) = if let Some((b, e)) = name.split_once('@') {
        (b, e)
    } else {
        (name, "jar")
    };

    let parts: Vec<&str> = base.split(':').collect();
    let group = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let classifier = parts.get(3).copied().unwrap_or("");

    let file_name = if classifier.is_empty() {
        format!("{}-{}.{}", artifact, version, ext)
    } else {
        format!("{}-{}-{}.{}", artifact, version, classifier, ext)
    };

    lib_dir.join(group).join(artifact).join(version).join(file_name)
}

/// Like `resolve_maven_path` but returns a `/`-separated relative path for URLs.
fn maven_relative_path(name: &str) -> String {
    let (base, ext) = if let Some((b, e)) = name.split_once('@') {
        (b, e)
    } else {
        (name, "jar")
    };

    let parts: Vec<&str> = base.split(':').collect();
    let group = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let classifier = parts.get(3).copied().unwrap_or("");

    let file_name = if classifier.is_empty() {
        format!("{}-{}.{}", artifact, version, ext)
    } else {
        format!("{}-{}-{}.{}", artifact, version, classifier, ext)
    };

    format!("{}/{}/{}/{}", group, artifact, version, file_name)
}

fn resolve_maven_path_from_name(lib_dir: &Path, name: &str) -> Result<PathBuf> {
    let path = resolve_maven_path(lib_dir, name);
    if !path.exists() {
        return Err(HexoError::Other(format!(
            "jar does not exist: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn get_jar_main_class(jar_path: &Path) -> Result<String> {
    let file = std::fs::File::open(jar_path)?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| HexoError::Other(e.to_string()))?;
    let manifest = archive
        .by_name("META-INF/MANIFEST.MF")
        .map_err(|e| HexoError::Other(e.to_string()))?;
    use std::io::Read;
    let mut content = String::new();
    let mut r = manifest;
    r.read_to_string(&mut content)?;
    for line in content.lines() {
        if line.starts_with("Main-Class:") {
            return Ok(line["Main-Class:".len()..].trim().to_string());
        }
    }
    Err(HexoError::Other(format!(
        "no Main-Class found in {}",
        jar_path.display()
    )))
}

fn path_str(p: &Path) -> String {
    let path = p.to_string_lossy().replace('\\', "/");
    if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        path.strip_prefix("//?/").map(str::to_owned).unwrap_or(path)
    }
}

fn classpath_separator() -> &'static str {
    if cfg!(target_os = "windows") { ";" } else { ":" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    #[test]
    fn processor_paths_are_readable_by_java_on_windows() {
        assert_eq!(path_str(Path::new(r"\\?\C:\games\file.jar")), "C:/games/file.jar");
        assert_eq!(path_str(Path::new(r"\\?\UNC\host\share\file.jar")), "//host/share/file.jar");
    }

    #[test]
    fn processor_error_keeps_only_the_last_lines() {
        let stdout = b"Applying: a\n\nnet/minecraft/A.class\nnet/minecraft/B.class\n";
        let stderr = b"Exception in thread main\n  at Patcher.run\n";
        assert_eq!(
            output_tail(stdout, stderr, 3),
            "net/minecraft/B.class\nException in thread main\n  at Patcher.run"
        );
        assert_eq!(output_tail(b"", b"", 5), "");
    }

    async fn base_config(directory: &Path) {
        fs::create_dir_all(directory).await.unwrap();
        InstanceConfig {
            version_id: "1.12.2".into(),
            loader_type: LoaderType::Vanilla,
            main_class: "net.minecraft.client.main.Main".into(),
            start_args: vec!["--vanilla-only".into()],
            lib_list: vec![LibEntry {
                name: "test:vanilla:1".into(),
                path: directory.join("vanilla.jar"),
                sha1: String::new(),
            }],
            natives: vec![],
            assets_id: "1.12".into(),
            java_version: 8,
        }.save(directory).await.unwrap();
    }

    fn write_installer(path: &Path, entries: &[(&str, &[u8])]) {
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, content) in entries {
            archive.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(content).unwrap();
        }
        archive.finish().unwrap();
    }

    fn embedded_library() -> ForgeLibrary {
        serde_json::from_value(json!({
            "name": "test:forge:1",
            "downloads": {"artifact": {
                "path": "test/forge/1/forge-1.jar",
                "url": "",
                "sha1": "a9993e364706816aba3e25717850c26c9cd0d89d"
            }}
        })).unwrap()
    }

    #[tokio::test]
    async fn modern_installer_without_processors_supports_embedded_legacy_forge() {
        let root = tempfile::tempdir().unwrap();
        let installer = root.path().join("installer.jar");
        let instance = root.path().join("instance");
        let libraries = root.path().join("libraries");
        base_config(&instance).await;
        let library = embedded_library();
        let version = serde_json::to_vec(&json!({
            "mainClass": "net.minecraft.launchwrapper.Launch",
            "minecraftArguments": "--username ${auth_player_name} --tweakClass net.minecraftforge.fml.common.launcher.FMLTweaker",
            "libraries": [library],
        })).unwrap();
        write_installer(&installer, &[
            ("version.json", &version),
            ("maven/test/forge/1/forge-1.jar", b"abc"),
        ]);
        let profile = ForgeInstallProfile {
            libraries: vec![library], processors: vec![], data: HashMap::new(),
        };
        install_forge_modern(
            &installer, &profile, "test", &instance, &libraries,
            Path::new("java-must-not-run"), root.path(), LoaderType::Forge, no_progress(),
        ).await.unwrap();
        let config = InstanceConfig::load(&instance).await.unwrap();
        assert_eq!(config.loader_type, LoaderType::Forge);
        assert_eq!(config.main_class, "net.minecraft.launchwrapper.Launch");
        assert_eq!(config.start_args, [
            "--username", "${auth_player_name}", "--tweakClass",
            "net.minecraftforge.fml.common.launcher.FMLTweaker",
        ]);
        assert_eq!(config.lib_list.len(), 2);
        assert_eq!(config.lib_list[0].name, "test:forge:1");
        assert_eq!(fs::read(&config.lib_list[0].path).await.unwrap(), b"abc");
        assert!(verify_sha1(&config.lib_list[0].path, &config.lib_list[0].sha1).await);
        assert_eq!(config.lib_list[1].name, "test:vanilla:1");
        assert_eq!(config.assets_id, "1.12");
    }

    #[tokio::test]
    async fn generated_libraries_must_exist_after_processors_and_remain_on_classpath() {
        let root = tempfile::tempdir().unwrap();
        let installer = root.path().join("installer.jar");
        write_installer(&installer, &[]);
        let libraries = vec![embedded_library()];
        let before = prepare_forge_libraries(&installer, &libraries, root.path(), false).await.unwrap();
        assert!(before.is_empty());
        let error = prepare_forge_libraries(&installer, &libraries, root.path(), true).await.unwrap_err();
        assert!(error.to_string().contains("test:forge:1"));
        assert!(error.to_string().contains("maven/test/forge/1/forge-1.jar"));
        let generated = root.path().join(&libraries[0].downloads.artifact.path);
        fs::create_dir_all(generated.parent().unwrap()).await.unwrap();
        fs::write(&generated, b"abc").await.unwrap();
        let after = prepare_forge_libraries(&installer, &libraries, root.path(), true).await.unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].path, generated);
        fs::write(&generated, b"corrupt").await.unwrap();
        assert!(prepare_forge_libraries(&installer, &libraries, root.path(), false).await.unwrap().is_empty());
        assert!(matches!(
            prepare_forge_libraries(&installer, &libraries, root.path(), true).await,
            Err(HexoError::ChecksumMismatch { .. }),
        ));
    }

    #[tokio::test]
    async fn embedded_library_checksums_are_verified() {
        let root = tempfile::tempdir().unwrap();
        let installer = root.path().join("installer.jar");
        write_installer(&installer, &[("maven/test/forge/1/forge-1.jar", b"corrupt")]);
        assert!(matches!(
            prepare_forge_libraries(&installer, &[embedded_library()], root.path(), true).await,
            Err(HexoError::ChecksumMismatch { .. }),
        ));
    }

    #[test]
    fn modern_forge_arguments_keep_jvm_and_game_arguments_in_their_sections() {
        let version: ForgeVersionJson = serde_json::from_value(json!({
            "mainClass": "forge.Main", "libraries": [],
            "arguments": {"jvm": ["-Dforge=true"], "game": ["--launchTarget", "forgeclient"]},
        })).unwrap();
        let mut args = ["-cp", "${classpath}", "${mainClass}", "--username", "${auth_player_name}"]
            .map(str::to_owned).to_vec();
        merge_forge_arguments(&mut args, &version.arguments);
        assert_eq!(args, [
            "-Dforge=true", "-cp", "${classpath}", "${mainClass}",
            "--launchTarget", "forgeclient", "--username", "${auth_player_name}",
        ]);
    }

    #[tokio::test]
    #[ignore = "requires network"]
    async fn forge_1_12_2_2864_installs_embedded_jar_and_legacy_arguments() {
        let root = tempfile::tempdir().unwrap();
        let instance = root.path().join("instance/test");
        base_config(&instance).await;
        install_forge_like(
            "1.12.2", "1.12.2-14.23.5.2864",
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.12.2-14.23.5.2864/forge-1.12.2-14.23.5.2864-installer.jar",
            "test", Path::new("java-must-not-run"), root.path(), LoaderType::Forge, no_progress(),
        ).await.unwrap();
        let config = InstanceConfig::load(&instance).await.unwrap();
        assert_eq!(config.main_class, "net.minecraft.launchwrapper.Launch");
        assert_eq!(config.loader_type, LoaderType::Forge);
        assert!(config.start_args.iter().any(|arg| arg == "net.minecraftforge.fml.common.launcher.FMLTweaker"));
        for library in config.lib_list.iter().filter(|library| library.name != "test:vanilla:1") {
            assert!(verify_sha1(&library.path, &library.sha1).await, "{}", library.name);
        }
        let forge = config.lib_list.iter().find(|lib| lib.name == "net.minecraftforge:forge:1.12.2-14.23.5.2864").unwrap();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&forge.path).unwrap()).unwrap();
        assert!(archive.by_name("net/minecraftforge/fml/common/launcher/FMLTweaker.class").is_ok());
    }

    fn legacy_profile(libraries: serde_json::Value) -> LegacyInstallProfile {
        serde_json::from_value(json!({
            "install": {
                "path": "net.minecraftforge:minecraftforge:9.11.1.1345",
                "filePath": "minecraftforge-universal-1.6.4-9.11.1.1345.jar"
            },
            "versionInfo": {
                "mainClass": "net.minecraft.launchwrapper.Launch",
                "minecraftArguments": "--tweakClass cpw.mods.fml.common.launcher.FMLTweaker",
                "libraries": libraries
            }
        })).unwrap()
    }

    #[test]
    fn legacy_native_archives_use_classifiers_and_stay_off_the_classpath() {
        let profile = legacy_profile(json!([
            {"name": "net.minecraftforge:minecraftforge:9.11.1.1345"},
            {"name": "net.minecraft:launchwrapper:1.8"},
            {
                "name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.0",
                "natives": {
                    "linux": "natives-linux",
                    "windows": "natives-windows",
                    "osx": "natives-osx"
                }
            },
            {
                "name": "net.java.jinput:jinput-platform:2.0.5",
                "natives": {"linux": "natives-linux", "windows": "natives-windows"}
            }
        ]));
        for platform in ["linux", "windows", "osx"] {
            let (tasks, libraries, natives) = legacy_library_downloads(
                &profile, Path::new("libraries"), platform,
            );
            assert_eq!(libraries.len(), 2);
            assert_eq!(libraries[0].name, profile.install.path);
            assert_eq!(libraries[1].name, "net.minecraft:launchwrapper:1.8");
            assert_eq!(natives.len(), if platform == "osx" { 1 } else { 2 });
            assert_eq!(tasks.len(), natives.len() + 1);
            let expected = format!(
                "org/lwjgl/lwjgl/lwjgl-platform/2.9.0/lwjgl-platform-2.9.0-natives-{platform}.jar"
            );
            assert!(tasks.iter().any(|task| {
                task.url == format!("https://libraries.minecraft.net/{expected}")
                    && task.path == Path::new("libraries").join(&expected)
            }));
            assert!(tasks.iter().all(|task| !task.url.ends_with("lwjgl-platform-2.9.0.jar")));
        }
    }

    #[test]
    fn legacy_library_rules_and_client_requirements_are_respected() {
        let other_os = if cfg!(target_os = "windows") { "linux" } else { "windows" };
        let profile = legacy_profile(json!([
            {"name": "test:server-only:1", "clientreq": false},
            {"name": "test:other-os:1", "rules": [{"action": "allow", "os": {"name": other_os}}]},
            {"name": "test:disallowed:1", "rules": [{"action": "disallow"}]},
            {"name": "test:no-linux-native:1", "natives": {"windows": "natives-windows"}},
            {"name": "test:required:1", "clientreq": true, "url": "https://maven.minecraftforge.net"}
        ]));
        let (tasks, libraries, natives) = legacy_library_downloads(
            &profile, Path::new("libraries"), "linux",
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].url, "https://maven.minecraftforge.net/test/required/1/required-1.jar");
        assert_eq!(libraries.len(), 1);
        assert!(natives.is_empty());
    }

    #[test]
    fn legacy_native_classifiers_expand_architecture() {
        let profile = legacy_profile(json!([{
            "name": "test:native:1",
            "natives": {"windows": "natives-windows-${arch}"}
        }]));
        let (tasks, libraries, natives) = legacy_library_downloads(
            &profile, Path::new("libraries"), "windows",
        );
        let arch = if cfg!(target_pointer_width = "64") { "64" } else { "32" };
        assert!(tasks[0].url.ends_with(&format!("native-1-natives-windows-{arch}.jar")));
        assert!(libraries.is_empty());
        assert_eq!(natives.len(), 1);
    }

    #[tokio::test]
    #[ignore = "requires network"]
    async fn legacy_1_6_4_installer_download_urls_exist() {
        let root = tempfile::tempdir().unwrap();
        let installer = root.path().join("installer.jar");
        download_file(&DownloadTask::new(
            "https://maven.minecraftforge.net/net/minecraftforge/forge/1.6.4-9.11.1.1345/forge-1.6.4-9.11.1.1345-installer.jar",
            &installer,
        )).await.unwrap();
        let profile: LegacyInstallProfile = read_json_from_zip(&installer, "install_profile.json")
            .await.unwrap();
        let (tasks, libraries, natives) = legacy_library_downloads(
            &profile, &root.path().join("libraries"), "linux",
        );
        assert_eq!(natives.len(), 2);
        assert!(libraries.iter().all(|library| !library.name.contains("-platform:")));
        let client = reqwest::Client::new();
        for task in tasks {
            let response = client.head(&task.url).send().await.unwrap();
            assert!(response.status().is_success(), "{}: {}", task.url, response.status());
        }
    }
}
