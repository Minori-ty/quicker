//! 配置持久化：主配置、密钥文件、导入导出与损坏自愈。
//!
//! 目录布局（Windows 默认在 `%APPDATA%\QuickerPanel`）：
//!
//! ```text
//! <root>/
//!   config.json         主配置：设置 + 动作（可导出 / 导入）
//!   secrets.json        DeepSeek API Key（不参与导出）
//!   plugins/*.json      外部插件清单（按主机路径配置，不参与导出）
//! ```
//!
//! 设置环境变量 `QUICKER_PANEL_HOME` 可把 `<root>` 指到任意目录（便携模式）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::model::{Config, CONFIG_VERSION};

/// 覆盖配置根目录的环境变量名（便携模式）。
pub const HOME_ENV: &str = "QUICKER_PANEL_HOME";

/// 提供 DeepSeek API Key 的环境变量名，优先级高于 `secrets.json`。
pub const API_KEY_ENV: &str = "DEEPSEEK_API_KEY";

/// 主配置文件名。
pub const CONFIG_FILE: &str = "config.json";
/// 密钥文件名。
pub const SECRETS_FILE: &str = "secrets.json";
/// 外部插件目录名。
pub const PLUGINS_DIR: &str = "plugins";

/// 单独存放的敏感信息，绝不写入导出文件。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Secrets {
    /// DeepSeek API Key。
    pub deepseek_api_key: String,
}

/// 配置根目录与读写入口。
#[derive(Debug, Clone)]
pub struct ConfigStore {
    root: PathBuf,
}

/// [`ConfigStore::load`] 的结果：配置本体 + 需要提示用户的恢复信息。
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    /// 加载（或恢复出的默认）配置。
    pub config: Config,
    /// 发生了损坏恢复等异常时需要告知用户的说明。
    pub notice: Option<String>,
}

impl ConfigStore {
    /// 在指定目录上创建存储（目录不必已存在）。
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 按「环境变量 → 系统配置目录 → 程序所在目录」的顺序定位配置根目录。
    #[must_use]
    pub fn discover() -> Self {
        if let Ok(custom) = std::env::var(HOME_ENV) {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return Self::at(PathBuf::from(trimmed));
            }
        }
        if let Some(dirs) = directories::ProjectDirs::from("", "", "QuickerPanel") {
            return Self::at(dirs.config_dir().to_path_buf());
        }
        let fallback = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        Self::at(fallback.join(".quicker-panel"))
    }

    /// 配置根目录。
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 主配置文件路径。
    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.root.join(CONFIG_FILE)
    }

    /// 密钥文件路径。
    #[must_use]
    pub fn secrets_path(&self) -> PathBuf {
        self.root.join(SECRETS_FILE)
    }

    /// 外部插件目录路径。
    #[must_use]
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join(PLUGINS_DIR)
    }

    /// 创建配置根目录与插件目录，返回插件目录路径。
    ///
    /// # Errors
    ///
    /// 目录创建失败时返回 [`ConfigError::Io`]。
    pub fn ensure_dirs(&self) -> Result<PathBuf, ConfigError> {
        let plugins = self.plugins_dir();
        std::fs::create_dir_all(&plugins).map_err(|e| io_err(&plugins, &e))?;
        Ok(plugins)
    }

    /// 读取主配置；文件不存在时返回默认配置。
    ///
    /// 解析失败时把损坏文件改名为 `config.broken-<时间戳>.json` 备份，
    /// 返回默认配置并在 [`LoadOutcome::notice`] 中说明，绝不 panic。
    #[must_use]
    pub fn load(&self) -> LoadOutcome {
        let path = self.config_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return LoadOutcome {
                    config: Config::default(),
                    notice: None,
                };
            }
            Err(e) => {
                return LoadOutcome {
                    config: Config::default(),
                    notice: Some(format!("读取配置失败（{e}），本次使用默认配置")),
                };
            }
        };

        match serde_json::from_str::<Config>(&text) {
            Ok(mut config) => {
                if config.version > CONFIG_VERSION {
                    let notice = format!(
                        "配置版本 {} 高于程序支持的 {}，已备份并恢复默认配置，请升级程序",
                        config.version, CONFIG_VERSION
                    );
                    let backup = self.quarantine(&path);
                    return LoadOutcome {
                        config: Config::default(),
                        notice: Some(match backup {
                            Some(name) => format!("{notice}（原文件已备份为 {name}）"),
                            None => notice,
                        }),
                    };
                }
                config.normalize();
                LoadOutcome {
                    config,
                    notice: None,
                }
            }
            Err(e) => {
                let backup = self.quarantine(&path);
                let notice = match backup {
                    Some(name) => format!("配置文件损坏（{e}），已备份为 {name} 并恢复默认配置"),
                    None => format!("配置文件损坏（{e}），已恢复默认配置"),
                };
                LoadOutcome {
                    config: Config::default(),
                    notice: Some(notice),
                }
            }
        }
    }

    /// 原子写入主配置（先写临时文件再改名，避免半截文件）。
    ///
    /// # Errors
    ///
    /// 目录创建、序列化或写入失败时返回 [`ConfigError`]。
    pub fn save(&self, config: &Config) -> Result<(), ConfigError> {
        let path = self.config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
        }
        let json = serde_json::to_string_pretty(config)?;
        write_atomic(&path, &json)
    }

    /// 读取密钥文件；文件缺失或损坏时返回空密钥。
    #[must_use]
    pub fn load_secrets(&self) -> Secrets {
        let path = self.secrets_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Secrets::default(),
        }
    }

    /// 写入密钥文件。
    ///
    /// # Errors
    ///
    /// 目录创建或写入失败时返回 [`ConfigError`]。
    pub fn save_secrets(&self, secrets: &Secrets) -> Result<(), ConfigError> {
        let path = self.secrets_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
        }
        let json = serde_json::to_string_pretty(secrets)?;
        write_atomic(&path, &json)
    }

    /// 把配置导出到指定路径（只包含 `Config`，天然不含 API Key 与插件清单）。
    ///
    /// # Errors
    ///
    /// 序列化或写入失败时返回 [`ConfigError`]。
    pub fn export_to(&self, config: &Config, path: &Path) -> Result<(), ConfigError> {
        let json = config.to_export_json()?;
        write_atomic(path, &json)
    }

    /// 从导出文件读取并校验配置。
    ///
    /// # Errors
    ///
    /// 读取失败返回 [`ConfigError::Io`]；内容非法返回 [`ConfigError::Parse`] 或
    /// [`ConfigError::Invalid`] / [`ConfigError::UnsupportedVersion`]。
    pub fn import_from(&self, path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|e| io_err(path, &e))?;
        Config::from_import_json(&text)
    }

    /// 把损坏的配置文件改名备份，返回备份文件名（失败时返回 `None`）。
    fn quarantine(&self, path: &Path) -> Option<String> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let name = format!("config.broken-{stamp}.json");
        let target = self.root.join(&name);
        match std::fs::rename(path, &target) {
            Ok(()) => Some(name),
            Err(e) => {
                log::warn!("备份损坏配置失败：{e}");
                None
            }
        }
    }
}

/// 解析实际生效的 DeepSeek API Key：环境变量优先，其次 secrets 文件。
///
/// 返回 `None` 表示两处都没有非空值。
#[must_use]
pub fn resolve_api_key(secrets: &Secrets) -> Option<String> {
    let from_env = std::env::var(API_KEY_ENV).unwrap_or_default();
    let env_trimmed = from_env.trim();
    if !env_trimmed.is_empty() {
        return Some(env_trimmed.to_owned());
    }
    let from_file = secrets.deepseek_api_key.trim();
    if from_file.is_empty() {
        None
    } else {
        Some(from_file.to_owned())
    }
}

/// 环境变量 `DEEPSEEK_API_KEY` 是否已提供非空值。
#[must_use]
pub fn env_api_key_present() -> bool {
    std::env::var(API_KEY_ENV)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

fn io_err(path: &Path, source: &std::io::Error) -> ConfigError {
    ConfigError::Io {
        path: path.display().to_string(),
        source: std::io::Error::new(source.kind(), source.to_string()),
    }
}

fn write_atomic(path: &Path, content: &str) -> Result<(), ConfigError> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, content).map_err(|e| io_err(&tmp, &e))?;
    std::fs::rename(&tmp, path).map_err(|e| io_err(path, &e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Accent, Action, IconId, Step};
    use serde_json::json;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "quicker-panel-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn sample_config() -> Config {
        let mut cfg = Config::default();
        cfg.actions.push(Action {
            id: "a-1".to_owned(),
            name: "打开记事本".to_owned(),
            icon: IconId::File,
            color: Accent::Sky,
            description: "测试动作".to_owned(),
            steps: vec![Step::new(
                "launch",
                json!({"path": "C:\\Windows\\System32\\notepad.exe"}),
            )],
            icon_image: None,
        });
        cfg
    }

    #[test]
    fn load_missing_returns_default_without_notice() {
        let store = ConfigStore::at(temp_root("missing"));
        let out = store.load();
        assert!(out.notice.is_none());
        assert_eq!(out.config, Config::default());
    }

    #[test]
    fn save_then_load_roundtrip() {
        let store = ConfigStore::at(temp_root("roundtrip"));
        let cfg = sample_config();
        store.save(&cfg).expect("保存成功");
        let out = store.load();
        assert!(out.notice.is_none());
        assert_eq!(out.config, cfg);
    }

    #[test]
    fn corrupted_config_is_quarantined_with_notice() {
        let root = temp_root("corrupt");
        let store = ConfigStore::at(&root);
        std::fs::write(store.config_path(), "{ this is not json").expect("写入坏文件");
        let out = store.load();
        assert_eq!(out.config, Config::default());
        let notice = out.notice.expect("应有恢复提示");
        assert!(notice.contains("损坏"), "提示应说明损坏：{notice}");
        assert!(!store.config_path().exists(), "坏文件应被移走");
        let backups = std::fs::read_dir(&root)
            .expect("读取目录")
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.broken-")
            })
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn future_version_is_quarantined_with_notice() {
        let root = temp_root("future");
        let store = ConfigStore::at(&root);
        let cfg = Config {
            version: CONFIG_VERSION + 5,
            ..Config::default()
        };
        std::fs::write(
            store.config_path(),
            serde_json::to_string(&cfg).expect("序列化"),
        )
        .expect("写入");
        let out = store.load();
        assert!(out.notice.expect("应有提示").contains("版本"));
        assert_eq!(out.config, Config::default());
    }

    #[test]
    fn secrets_roundtrip_and_missing_default() {
        let store = ConfigStore::at(temp_root("secrets"));
        assert_eq!(store.load_secrets(), Secrets::default());
        let secrets = Secrets {
            deepseek_api_key: "sk-test-123".to_owned(),
        };
        store.save_secrets(&secrets).expect("保存密钥");
        assert_eq!(store.load_secrets(), secrets);
    }

    #[test]
    fn broken_secrets_fall_back_to_empty() {
        let store = ConfigStore::at(temp_root("secrets-broken"));
        std::fs::create_dir_all(store.root()).expect("建目录");
        std::fs::write(store.secrets_path(), "not-json").expect("写入");
        assert_eq!(store.load_secrets(), Secrets::default());
    }

    #[test]
    fn export_does_not_contain_api_key() {
        let store = ConfigStore::at(temp_root("export"));
        store.ensure_dirs().expect("建目录");
        let secrets = Secrets {
            deepseek_api_key: "sk-super-secret".to_owned(),
        };
        store.save_secrets(&secrets).expect("保存密钥");
        let out_file = store.root().join("bundle.json");
        store.export_to(&sample_config(), &out_file).expect("导出");
        let text = std::fs::read_to_string(&out_file).expect("读取导出文件");
        assert!(!text.contains("sk-super-secret"));
        let back = store.import_from(&out_file).expect("导入");
        assert_eq!(back.actions.len(), 1);
        assert_eq!(back.actions[0].name, "打开记事本");
    }

    #[test]
    fn import_reports_io_parse_and_validation_errors() {
        let store = ConfigStore::at(temp_root("import"));
        let missing = store.root().join("nope.json");
        assert!(matches!(
            store.import_from(&missing),
            Err(ConfigError::Io { .. })
        ));

        let bad_json = store.root().join("bad.json");
        std::fs::write(&bad_json, "{} trailing").expect("写入");
        assert!(matches!(
            store.import_from(&bad_json),
            Err(ConfigError::Parse(_))
        ));

        let bad_content = store.root().join("invalid.json");
        std::fs::write(
            &bad_content,
            r#"{"version":1,"actions":[{"id":"x","name":"","steps":[]}]}"#,
        )
        .expect("写入");
        assert!(matches!(
            store.import_from(&bad_content),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn ensure_dirs_creates_plugins_dir() {
        let store = ConfigStore::at(temp_root("dirs").join("nested"));
        let plugins = store.ensure_dirs().expect("创建目录");
        assert!(plugins.is_dir());
        assert_eq!(
            plugins.file_name().and_then(|n| n.to_str()),
            Some("plugins")
        );
    }

    #[test]
    fn atomic_save_leaves_no_tmp_file() {
        let store = ConfigStore::at(temp_root("atomic"));
        store.save(&sample_config()).expect("保存");
        let tmp = store.config_path().with_extension("json.tmp");
        assert!(!tmp.exists());
    }
}
