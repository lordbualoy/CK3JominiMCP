//! Server configuration and allowed filesystem roots.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One configured allowed directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AllowedDirConfig {
    pub path: PathBuf,
    /// Whether files inside this root may be modified. Defaults to `true` for
    /// normal mod directories. Vanilla game directories should be `false`.
    #[serde(default = "default_true")]
    pub writable: bool,
    /// Explicit read-only flag accepted as an alias for `!writable`. When
    /// present this takes precedence over `writable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl AllowedDirConfig {
    /// Effective writability, forcing the `vanilla` root to be read-only.
    pub fn is_writable(&self) -> bool {
        if self.label.as_deref() == Some("vanilla") {
            return false;
        }
        match self.read_only {
            Some(read_only) => !read_only,
            None => self.writable,
        }
    }
}

/// One named root in the `roots` section of the configuration.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RootConfig {
    pub path: PathBuf,
    /// When true the root is never written to. `vanilla` is always read-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Compatibility alias for `!read_only`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writable: Option<bool>,
}

impl<'de> Deserialize<'de> for RootConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Path(PathBuf),
            Object {
                path: PathBuf,
                #[serde(default)]
                read_only: Option<bool>,
                #[serde(default)]
                writable: Option<bool>,
            },
        }
        Ok(match Repr::deserialize(deserializer)? {
            Repr::Path(path) => RootConfig {
                path,
                read_only: None,
                writable: None,
            },
            Repr::Object {
                path,
                read_only,
                writable,
            } => RootConfig {
                path,
                read_only,
                writable,
            },
        })
    }
}

impl RootConfig {
    pub fn is_writable(&self, name: &str) -> bool {
        if name == "vanilla" {
            return false;
        }
        match self.read_only {
            Some(read_only) => !read_only,
            None => self.writable.unwrap_or(true),
        }
    }
}

/// Maps relative paths from one named root to another.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RootMapping {
    #[serde(alias = "from", alias = "source")]
    pub source_root: String,
    #[serde(alias = "to", alias = "destination")]
    pub destination_root: String,
    #[serde(default = "default_true")]
    pub preserve_relative_paths: bool,
}

pub fn default_root_mappings() -> Vec<RootMapping> {
    vec![
        RootMapping {
            source_root: "vanilla".to_string(),
            destination_root: "mod".to_string(),
            preserve_relative_paths: true,
        },
        RootMapping {
            source_root: "mod".to_string(),
            destination_root: "modded_vanilla".to_string(),
            preserve_relative_paths: true,
        },
    ]
}

/// Server configuration. All fields have documented defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub allowed_dirs: Vec<AllowedDirConfig>,
    /// Named roots (`vanilla`, `mod`, `modded_vanilla`).
    #[serde(default)]
    pub roots: BTreeMap<String, RootConfig>,
    /// Root-to-root path transfer mappings.
    #[serde(default = "default_root_mappings")]
    pub root_mappings: Vec<RootMapping>,
    /// Maximum number of documents held in the session cache (default 32).
    #[serde(default = "default_max_open_documents")]
    pub max_open_documents: usize,
    /// Maximum total estimated memory for cached documents (default 128 MB).
    #[serde(default = "default_max_total_cache_bytes")]
    pub max_total_cache_bytes: u64,
    /// Idle expiration for clean documents (default 30 minutes).
    #[serde(default = "default_idle_expiration_secs")]
    pub idle_expiration_secs: u64,
    /// Maximum individual file size that may be opened (default 32 MB).
    #[serde(default = "default_max_file_size_bytes")]
    pub max_file_size_bytes: u64,
    /// Upper bound for caller supplied result limits (default 5000).
    #[serde(default = "default_max_result_limit")]
    pub max_result_limit: usize,
    /// Default file extensions used by directory-wide tools.
    #[serde(default = "default_extensions")]
    pub default_extensions: Vec<String>,
}

pub fn default_true() -> bool {
    true
}
pub fn default_max_open_documents() -> usize {
    32
}
pub fn default_max_total_cache_bytes() -> u64 {
    128 * 1024 * 1024
}
pub fn default_idle_expiration_secs() -> u64 {
    30 * 60
}
pub fn default_max_file_size_bytes() -> u64 {
    32 * 1024 * 1024
}
pub fn default_max_result_limit() -> usize {
    5000
}
pub fn default_extensions() -> Vec<String> {
    vec!["txt".to_string()]
}

impl Default for Config {
    fn default() -> Self {
        Self {
            allowed_dirs: Vec::new(),
            roots: BTreeMap::new(),
            root_mappings: default_root_mappings(),
            max_open_documents: default_max_open_documents(),
            max_total_cache_bytes: default_max_total_cache_bytes(),
            idle_expiration_secs: default_idle_expiration_secs(),
            max_file_size_bytes: default_max_file_size_bytes(),
            max_result_limit: default_max_result_limit(),
            default_extensions: default_extensions(),
        }
    }
}

impl Config {
    /// A configuration allowing one directory with the given writability.
    pub fn for_root(path: impl Into<PathBuf>, writable: bool) -> Self {
        Self {
            allowed_dirs: vec![AllowedDirConfig {
                path: path.into(),
                writable,
                read_only: None,
                label: None,
            }],
            ..Self::default()
        }
    }

    /// A configuration with the three standard named roots.
    pub fn for_named_roots(
        vanilla: impl Into<PathBuf>,
        mod_dir: impl Into<PathBuf>,
        modded_vanilla: impl Into<PathBuf>,
    ) -> Self {
        let mut roots = BTreeMap::new();
        roots.insert(
            "vanilla".to_string(),
            RootConfig {
                path: vanilla.into(),
                read_only: Some(true),
                writable: None,
            },
        );
        roots.insert(
            "mod".to_string(),
            RootConfig {
                path: mod_dir.into(),
                read_only: Some(false),
                writable: None,
            },
        );
        roots.insert(
            "modded_vanilla".to_string(),
            RootConfig {
                path: modded_vanilla.into(),
                read_only: Some(false),
                writable: None,
            },
        );
        let mut config = Self {
            roots,
            ..Self::default()
        };
        config.normalize_roots();
        config
    }

    /// Fold `roots` into `allowed_dirs` so the path policy and legacy tools
    /// share one root table. Safe to call multiple times.
    pub fn normalize_roots(&mut self) {
        let named: Vec<(String, RootConfig)> = self
            .roots
            .iter()
            .map(|(name, root)| (name.clone(), root.clone()))
            .collect();
        for (name, root) in named {
            if self
                .allowed_dirs
                .iter()
                .any(|dir| dir.label.as_deref() == Some(name.as_str()))
            {
                continue;
            }
            let writable = root.is_writable(&name);
            self.allowed_dirs.push(AllowedDirConfig {
                path: root.path,
                writable,
                read_only: Some(!writable),
                label: Some(name),
            });
        }
    }

    /// Find the configured mapping for a source root, preferring an explicit
    /// destination when given.
    pub fn find_mapping(
        &self,
        source_root: &str,
        destination_root: Option<&str>,
    ) -> Option<&RootMapping> {
        self.root_mappings.iter().find(|mapping| {
            mapping.source_root == source_root
                && destination_root.is_none_or(|dest| mapping.destination_root == dest)
        })
    }

    /// Load configuration from a JSON config file (optional), environment
    /// variables and CLI arguments.
    ///
    /// Precedence:
    /// 1. Config file from `--config <path>` or `CK3_MCP_CONFIG`.
    /// 2. Numeric environment overrides.
    /// 3. Directory environment variables appended to `allowed_dirs`.
    /// 4. If no directory is configured, the current working directory is used
    ///    as a writable root.
    pub fn load(cli_config: Option<&Path>) -> Result<Self, String> {
        let config_path = cli_config
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CK3_MCP_CONFIG").map(PathBuf::from));

        let mut config = match config_path {
            Some(path) => {
                let raw = std::fs::read_to_string(&path)
                    .map_err(|e| format!("failed to read config file {}: {e}", path.display()))?;
                serde_json::from_str::<Config>(&raw)
                    .map_err(|e| format!("failed to parse config file {}: {e}", path.display()))?
            }
            None => Config::default(),
        };

        if let Some(v) = env_usize("CK3_MCP_MAX_OPEN_DOCUMENTS")? {
            config.max_open_documents = v.max(1);
        }
        if let Some(v) = env_u64("CK3_MCP_MAX_TOTAL_CACHE_BYTES")? {
            config.max_total_cache_bytes = v.max(1);
        }
        if let Some(v) = env_u64("CK3_MCP_IDLE_EXPIRATION_SECS")? {
            config.idle_expiration_secs = v;
        }
        if let Some(v) = env_u64("CK3_MCP_MAX_FILE_SIZE_BYTES")? {
            config.max_file_size_bytes = v.max(1);
        }
        if let Some(v) = env_usize("CK3_MCP_MAX_RESULT_LIMIT")? {
            config.max_result_limit = v.max(1);
        }

        if let Some(dirs) = env_path_list("CK3_MCP_ALLOWED_DIRS") {
            for dir in dirs {
                config.allowed_dirs.push(AllowedDirConfig {
                    path: dir,
                    writable: true,
                    read_only: None,
                    label: None,
                });
            }
        }
        if let Some(dirs) = env_path_list("CK3_MCP_MOD_DIRS") {
            for dir in dirs {
                config.allowed_dirs.push(AllowedDirConfig {
                    path: dir,
                    writable: true,
                    read_only: None,
                    label: Some("mod".to_string()),
                });
            }
        }
        if let Some(dirs) = env_path_list("CK3_MCP_READONLY_DIRS") {
            for dir in dirs {
                config.allowed_dirs.push(AllowedDirConfig {
                    path: dir,
                    writable: false,
                    read_only: None,
                    label: Some("readonly".to_string()),
                });
            }
        }
        if let Some(dir) = std::env::var_os("CK3_MCP_VANILLA_DIR") {
            let _allow_write = env_truthy("CK3_MCP_ALLOW_VANILLA_WRITE");
            config.allowed_dirs.push(AllowedDirConfig {
                path: PathBuf::from(dir),
                writable: false,
                read_only: Some(true),
                label: Some("vanilla".to_string()),
            });
        }
        if let Some(dir) = std::env::var_os("CK3_MCP_MODDED_VANILLA_DIR") {
            config.allowed_dirs.push(AllowedDirConfig {
                path: PathBuf::from(dir),
                writable: true,
                read_only: None,
                label: Some("modded_vanilla".to_string()),
            });
        }

        config.normalize_roots();

        if config.allowed_dirs.is_empty() {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("failed to determine current directory: {e}"))?;
            config.allowed_dirs.push(AllowedDirConfig {
                path: cwd,
                writable: true,
                read_only: None,
                label: Some("working_directory".to_string()),
            });
        }

        Ok(config)
    }
}

fn env_u64(name: &str) -> Result<Option<u64>, String> {
    match std::env::var(name) {
        Ok(raw) => raw
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|e| format!("invalid {name}='{raw}': {e}")),
        Err(_) => Ok(None),
    }
}

fn env_usize(name: &str) -> Result<Option<usize>, String> {
    match std::env::var(name) {
        Ok(raw) => raw
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|e| format!("invalid {name}='{raw}': {e}")),
        Err(_) => Ok(None),
    }
}

fn env_truthy(name: &str) -> bool {
    match std::env::var(name) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

fn env_path_list(name: &str) -> Option<Vec<PathBuf>> {
    let raw_os = std::env::var_os(name)?;
    let raw = raw_os.to_string_lossy();
    let mut out: Vec<PathBuf> = std::env::split_paths(&raw_os)
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    // On Unix `split_paths` splits on ':' which breaks Windows-style lists, but
    // on Windows it splits on ';' which is what CK3 users use.
    if out.is_empty() {
        // Allow comma separated lists as a fallback.
        out = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
    }
    if out.is_empty() { None } else { Some(out) }
}
