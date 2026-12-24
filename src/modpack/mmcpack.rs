//! MultiMC / Prism Launcher instance exports.
//!
//! An exported instance is a zip of the instance folder, either at the archive root or
//! inside a single top-level folder (`MyPack/`). It holds:
//!
//! - `mmc-pack.json`: the components (`net.minecraft`, `net.neoforged`,
//!   `net.minecraftforge`, `net.fabricmc.fabric-loader`, ...) with their versions.
//! - `instance.cfg`: an INI file whose `name` is the instance name.
//! - `minecraft/` or `.minecraft/`: the game directory. Like Prism, `minecraft/` wins
//!   when both exist.
//!
//! Nothing is downloaded: all content is inside the archive. Custom components,
//! `jarmods/` and LiteLoader cannot be installed and are reported in `skipped`.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{
    error::{HexoError, Result},
    install::{loader::ProgressFn, vanilla::LoaderType},
    modpack::{
        extract_zip_dir, install_pack_loader, instance_game_dir, ModpackInfo,
        ModpackInstallResult,
    },
};

pub const MMC_PACK_FILE: &str = "mmc-pack.json";
pub const MMC_INSTANCE_FILE: &str = "instance.cfg";

const GAME_DIRS: [&str; 2] = ["minecraft", ".minecraft"];
const JARMODS_DIR: &str = "jarmods";

/// Components that only provide libraries for another component.
const LIBRARY_COMPONENTS: [&str; 4] = [
    "org.lwjgl",
    "org.lwjgl3",
    "net.fabricmc.intermediary",
    "org.quiltmc.hashed",
];

/// `mmc-pack.json` of a MultiMC / Prism instance.
#[derive(Debug, Deserialize, Serialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MmcPackJson {
    pub format_version: u32,
    pub components: Vec<MmcComponent>,
}

#[derive(Debug, Deserialize, Serialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct MmcComponent {
    /// Component id, e.g. `net.minecraft` or `net.neoforged`.
    pub uid: String,
    pub version: Option<String>,
    pub cached_version: Option<String>,
    pub cached_name: Option<String>,
    pub dependency_only: bool,
}

impl MmcComponent {
    /// The selected version, falling back to the cached one.
    fn selected_version(&self) -> Option<String> {
        self.version
            .as_deref()
            .or(self.cached_version.as_deref())
            .map(str::trim)
            .filter(|version| !version.is_empty())
            .map(str::to_string)
    }
}

/// A parsed MultiMC / Prism instance export.
#[derive(Debug, Clone)]
pub struct MmcPack {
    pub pack: MmcPackJson,
    /// Key/value pairs of `instance.cfg`.
    pub instance: Vec<(String, String)>,
    /// Folder holding `mmc-pack.json` inside the archive, empty when it is the root.
    pub root: String,
    /// Game directory relative to the archive root (`MyPack/.minecraft`).
    pub game_dir: Option<String>,
    /// Whether the archive carries `jarmods/`, which cannot be installed.
    pub has_jarmods: bool,
}

impl MmcPack {
    /// The value of an `instance.cfg` key.
    pub fn instance_value(&self, key: &str) -> Option<&str> {
        self.instance
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    fn component(&self, uid: &str) -> Option<&MmcComponent> {
        self.pack.components.iter().find(|c| c.uid == uid)
    }

    pub fn info(&self) -> Result<ModpackInfo> {
        let mc_version = self
            .component("net.minecraft")
            .and_then(MmcComponent::selected_version)
            .ok_or_else(|| {
                HexoError::Other("MultiMC instance has no net.minecraft component".into())
            })?;

        for (uid, name) in [
            ("org.quiltmc.quilt-loader", "quilt"),
            ("net.legacyfabric.intermediary", "legacyfabric"),
        ] {
            if let Some(component) = self.component(uid) {
                return Err(HexoError::UnsupportedLoader(format!(
                    "{} {}",
                    name,
                    component.selected_version().unwrap_or_default()
                )));
            }
        }

        let (loader, loader_version) = [
            ("net.neoforged", LoaderType::NeoForge),
            ("net.minecraftforge", LoaderType::Forge),
            ("net.fabricmc.fabric-loader", LoaderType::Fabric),
        ]
        .into_iter()
        .find_map(|(uid, loader)| {
            self.component(uid)
                .map(|component| (loader, component.selected_version()))
        })
        .unwrap_or((LoaderType::Vanilla, None));

        let name = self
            .instance_value("name")
            .map(str::to_string)
            .or_else(|| (!self.root.is_empty()).then(|| self.root.clone()))
            .unwrap_or_else(|| "MultiMC instance".to_string());

        ModpackInfo {
            name,
            version: self.instance_value("ManagedPackVersionName").map(str::to_string),
            mc_version,
            loader,
            loader_version,
        }
        .validated()
    }

    /// Components that are neither the game, a supported loader nor a library provider,
    /// plus `jarmods/` when present.
    fn skipped(&self) -> Vec<String> {
        let mut skipped: Vec<String> = self
            .pack
            .components
            .iter()
            .filter(|c| {
                !matches!(
                    c.uid.as_str(),
                    "net.minecraft"
                        | "net.neoforged"
                        | "net.minecraftforge"
                        | "net.fabricmc.fabric-loader"
                ) && !LIBRARY_COMPONENTS.contains(&c.uid.as_str())
            })
            .map(|c| match c.selected_version() {
                Some(version) => format!("{} {}", c.uid, version),
                None => c.uid.clone(),
            })
            .collect();
        if self.has_jarmods {
            skipped.push(format!("{JARMODS_DIR}/"));
        }
        skipped
    }
}

/// Find the folder holding `mmc-pack.json`: the archive root or a single top-level folder.
/// Returns `None` when the archive is not a MultiMC / Prism export.
pub(crate) fn find_root<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Option<String> {
    let mut nested = None;
    for name in names {
        let name = name.as_ref();
        if name == MMC_PACK_FILE {
            return Some(String::new());
        }
        if let Some((dir, file)) = name.split_once('/') {
            if file == MMC_PACK_FILE && !dir.is_empty() && dir != "__MACOSX" && nested.is_none() {
                nested = Some(dir.to_string());
            }
        }
    }
    nested
}

fn join_root(root: &str, path: &str) -> String {
    if root.is_empty() {
        path.to_string()
    } else {
        format!("{root}/{path}")
    }
}

/// Parse an `instance.cfg` (INI) into key/value pairs, ignoring sections and comments.
fn parse_instance_cfg(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';', '[']))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), unescape_ini(value.trim())))
        .collect()
}

/// Undo the quoting and backslash escapes written by MultiMC's INI writer and Qt's
/// `QSettings` (`\\`, `\"`, `\n`, `\t`, `\#`, `\xHHHH`).
fn unescape_ini(value: &str) -> String {
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value);
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('x') => {
                let mut hex = String::new();
                while let Some(&h) = chars.peek() {
                    if hex.len() == 4 || !h.is_ascii_hexdigit() {
                        break;
                    }
                    hex.push(h);
                    chars.next();
                }
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => out.push(decoded),
                    None => {
                        out.push_str("\\x");
                        out.push_str(&hex);
                    }
                }
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Every entry name of the archive; names that cannot be decoded are left out.
pub(crate) fn archive_names(archive: &zip::ZipArchive<std::fs::File>) -> Vec<String> {
    archive
        .file_names()
        .filter_map(|name| name.ok().map(|name| name.into_owned()))
        .collect()
}

/// Read a MultiMC / Prism instance export's metadata without installing it.
pub async fn read_mmc_pack(pack_path: &Path) -> Result<MmcPack> {
    let pack_path = pack_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<MmcPack> {
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&pack_path)?)?;
        let names = archive_names(&archive);
        let root = find_root(&names).ok_or_else(|| {
            HexoError::Other(format!("no {MMC_PACK_FILE} in {}", pack_path.display()))
        })?;

        let pack = serde_json::from_reader(archive.by_name(&join_root(&root, MMC_PACK_FILE))?)?;
        let instance = match archive.by_name(&join_root(&root, MMC_INSTANCE_FILE)) {
            Ok(mut entry) => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut entry, &mut text)?;
                parse_instance_cfg(&text)
            }
            Err(zip::result::ZipError::FileNotFound) => Vec::new(),
            Err(error) => return Err(error.into()),
        };

        let dir_prefix = |dir: &str| format!("{}/", join_root(&root, dir));
        let has_dir = |dir: &str| {
            let prefix = dir_prefix(dir);
            names.iter().any(|name| name.starts_with(&prefix))
        };
        let game_dir = GAME_DIRS
            .into_iter()
            .find(|dir| has_dir(dir))
            .map(|dir| join_root(&root, dir));
        let has_jarmods = names
            .iter()
            .any(|name| name.starts_with(&dir_prefix(JARMODS_DIR)) && !name.ends_with('/'));

        Ok(MmcPack { pack, instance, root, game_dir, has_jarmods })
    })
    .await
    .map_err(|e| HexoError::Other(e.to_string()))?
}

/// Install a MultiMC / Prism instance export into `instance/{instance_name}`.
pub async fn install_mmc_pack(
    pack_path: &Path,
    instance_name: &str,
    base_dir: &Path,
    java_path: Option<&Path>,
    progress: ProgressFn,
) -> Result<ModpackInstallResult> {
    let info = read_mmc_pack(pack_path).await?.info()?;
    install_pack_loader(&info, instance_name, base_dir, java_path, progress.clone()).await?;
    install_mmc_pack_files(pack_path, instance_name, base_dir, progress).await
}

/// Extract a MultiMC / Prism instance's game directory without installing Minecraft or
/// its loader.
pub async fn install_mmc_pack_files(
    pack_path: &Path,
    instance_name: &str,
    base_dir: &Path,
    progress: ProgressFn,
) -> Result<ModpackInstallResult> {
    let pack = read_mmc_pack(pack_path).await?;
    let info = pack.info()?;

    let game_dir = instance_game_dir(base_dir, instance_name);
    tokio::fs::create_dir_all(&game_dir).await?;

    if let Some(source) = &pack.game_dir {
        progress(0, 0, "Extracting overrides");
        extract_zip_dir(pack_path, source, &game_dir).await?;
    }

    Ok(ModpackInstallResult {
        info,
        manual_downloads: Vec::new(),
        skipped: pack.skipped(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pack(components: serde_json::Value, cfg: &str) -> MmcPack {
        MmcPack {
            pack: serde_json::from_value(json!({"formatVersion": 1, "components": components}))
                .unwrap(),
            instance: parse_instance_cfg(cfg),
            root: String::new(),
            game_dir: None,
            has_jarmods: false,
        }
    }

    #[test]
    fn reads_neoforge_components() {
        let pack = pack(
            json!([
                {"uid": "org.lwjgl3", "version": "3.4.1", "dependencyOnly": true},
                {"uid": "net.minecraft", "version": "26.1.2", "important": true},
                {"uid": "net.neoforged", "version": "26.1.2.87"}
            ]),
            "[General]\nConfigVersion=1.3\nInstanceType=OneSix\nname=TeaCon2026\n",
        );
        let info = pack.info().unwrap();
        assert_eq!(info.name, "TeaCon2026");
        assert_eq!(info.version, None);
        assert_eq!(info.mc_version, "26.1.2");
        assert_eq!(info.loader, LoaderType::NeoForge);
        assert_eq!(info.loader_version.as_deref(), Some("26.1.2.87"));
        assert!(pack.skipped().is_empty());
    }

    #[test]
    fn reads_fabric_and_forge_with_cached_versions() {
        let fabric = pack(
            json!([
                {"uid": "net.minecraft", "version": "1.21.1"},
                {"uid": "net.fabricmc.intermediary", "version": "1.21.1"},
                {"uid": "net.fabricmc.fabric-loader", "cachedVersion": "0.16.5"}
            ]),
            "",
        );
        let info = fabric.info().unwrap();
        assert_eq!(info.loader, LoaderType::Fabric);
        assert_eq!(info.loader_version.as_deref(), Some("0.16.5"));
        assert_eq!(info.name, "MultiMC instance");

        let forge = pack(
            json!([
                {"uid": "net.minecraft", "version": "1.20.1"},
                {"uid": "net.minecraftforge", "version": "47.2.0"},
                {"uid": "custom.optifine", "version": "HD_U_I6"}
            ]),
            "name=\"Pack, \\\"two\\\"\"\nManagedPackVersionName=1.0\n",
        );
        let info = forge.info().unwrap();
        assert_eq!(info.name, "Pack, \"two\"");
        assert_eq!(info.version.as_deref(), Some("1.0"));
        assert_eq!(info.loader, LoaderType::Forge);
        assert_eq!(info.loader_version.as_deref(), Some("47.2.0"));
        assert_eq!(forge.skipped(), ["custom.optifine HD_U_I6"]);
    }

    #[test]
    fn rejects_quilt_and_missing_minecraft() {
        let quilt = pack(
            json!([
                {"uid": "net.minecraft", "version": "1.21.1"},
                {"uid": "org.quiltmc.quilt-loader", "version": "0.26.0"}
            ]),
            "",
        );
        assert!(matches!(quilt.info(), Err(HexoError::UnsupportedLoader(_))));
        assert!(pack(json!([]), "").info().is_err());
    }

    #[test]
    fn unescapes_ini_values() {
        assert_eq!(unescape_ini(r"a\\b\#c"), r"a\b#c");
        assert_eq!(unescape_ini(r"\x6a2\x4e0b"), "\u{6a2}\u{4e0b}");
        assert_eq!(unescape_ini("\"quoted\""), "quoted");
    }

    #[test]
    fn finds_root_folder() {
        assert_eq!(find_root(["mmc-pack.json"]).as_deref(), Some(""));
        assert_eq!(
            find_root(["__MACOSX/mmc-pack.json", "Pack/mmc-pack.json"]).as_deref(),
            Some("Pack")
        );
        assert_eq!(find_root(["a/b/mmc-pack.json"]), None);
    }

    #[tokio::test]
    async fn installs_files_from_nested_instance() {
        use std::io::Write;
        use zip::write::{SimpleFileOptions, ZipWriter};

        let temp = tempfile::tempdir().unwrap();
        let pack_path = temp.path().join("pack.zip");
        let base = temp.path().join("launcher");
        {
            let mut zip = ZipWriter::new(std::fs::File::create(&pack_path).unwrap());
            let options = SimpleFileOptions::default();
            zip.add_directory("Pack/", options).unwrap();
            zip.start_file("Pack/mmc-pack.json", options).unwrap();
            zip.write_all(
                json!({"formatVersion": 1, "components": [
                    {"uid": "net.minecraft", "version": "1.21.1"},
                    {"uid": "net.neoforged", "version": "21.1.77"}
                ]})
                .to_string()
                .as_bytes(),
            )
            .unwrap();
            zip.start_file("Pack/instance.cfg", options).unwrap();
            zip.write_all(b"[General]\nname=Nested Pack\n").unwrap();
            zip.start_file("Pack/icon.png", options).unwrap();
            zip.write_all(b"png").unwrap();
            zip.start_file("Pack/.minecraft/config/a.toml", options).unwrap();
            zip.write_all(b"a = 1").unwrap();
            zip.start_file("Pack/.minecraft/mods/a.jar", options).unwrap();
            zip.write_all(b"jar").unwrap();
            zip.start_file("Pack/jarmods/old.zip", options).unwrap();
            zip.write_all(b"zip").unwrap();
            zip.finish().unwrap();
        }

        assert_eq!(
            super::super::detect_modpack_format(&pack_path).await.unwrap(),
            super::super::ModpackFormat::MultiMc
        );
        let preview = super::super::inspect_modpack(&pack_path).await.unwrap();
        assert_eq!(preview.file_count, 2);
        let result = super::super::install_modpack_files(
            &pack_path,
            "mmc",
            &base,
            None,
            crate::no_progress(),
        )
        .await
        .unwrap();
        let game = base.join("instance/mmc/.minecraft");
        assert_eq!(std::fs::read_to_string(game.join("config/a.toml")).unwrap(), "a = 1");
        assert_eq!(std::fs::read(game.join("mods/a.jar")).unwrap(), b"jar");
        assert!(!game.join("icon.png").exists());
        assert!(!game.join("instance.cfg").exists());
        assert_eq!(result.info.name, "Nested Pack");
        assert_eq!(result.info.loader, LoaderType::NeoForge);
        assert_eq!(result.info.loader_version.as_deref(), Some("21.1.77"));
        assert_eq!(result.skipped, ["jarmods/"]);
    }
}
