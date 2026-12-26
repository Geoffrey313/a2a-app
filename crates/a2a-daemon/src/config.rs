//! Typed daemon configuration, resolved once at startup.
//!
//! The data directory is resolved from, in order: an explicit `A2AD_DATA_DIR`,
//! then the shared workspace registry (`a2a-core::config`) when a configuration
//! file is present, then a local default. The registry is read and validated
//! only, never migrated, so starting the daemon has no write side effect.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use a2a_core::config::ConfigError;

const DEFAULT_ADDR: &str = "127.0.0.1:8787";
const DAEMON_STATE_DIR: &str = "daemon-state";
const DEFAULT_LOCAL_STATE_DIR: &str = ".a2ad-state";
const DEFAULT_CONFIG_RELATIVE: &str = ".a2a/config.yaml";

/// Resolved daemon configuration.
///
/// `allowed_root` and `worktrees_root` come from the workspace block of a
/// present `config.yaml`; they bound where project repositories and worktrees
/// may live on this host. They are `None` when no configuration is read, in
/// which case path-mutating project operations are refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    pub addr: SocketAddr,
    pub data_dir: PathBuf,
    pub allowed_root: Option<PathBuf>,
    pub worktrees_root: Option<PathBuf>,
}

/// Raw environment inputs, separated so resolution is testable.
#[derive(Debug, Default, Clone)]
pub struct EnvInputs {
    pub addr: Option<String>,
    pub data_dir: Option<String>,
    pub config_path: Option<String>,
}

/// The paths resolved from the environment and configuration.
struct ResolvedPaths {
    data_dir: PathBuf,
    allowed_root: Option<PathBuf>,
    worktrees_root: Option<PathBuf>,
}

/// A configuration resolution failure.
#[derive(Debug)]
pub enum DaemonConfigError {
    Addr(String),
    ConfigPathMissing(PathBuf),
    ConfigPathInaccessible(PathBuf, io::Error),
    Config(ConfigError),
}

impl std::fmt::Display for DaemonConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Addr(msg) => write!(f, "{msg}"),
            Self::ConfigPathMissing(path) => {
                write!(f, "configured A2A_CONFIG not found: {}", path.display())
            }
            Self::ConfigPathInaccessible(path, err) => {
                write!(f, "config path {} is not accessible: {err}", path.display())
            }
            Self::Config(err) => write!(f, "workspace configuration is invalid: {err}"),
        }
    }
}

impl std::error::Error for DaemonConfigError {}

/// Parse a bind address and require a loopback interface.
///
/// The port is free to change, including 0 in tests; a non-loopback address is
/// rejected so the daemon cannot be exposed on an external interface.
pub fn parse_loopback(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw
        .parse()
        .map_err(|e| format!("invalid bind address '{raw}': {e}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "bind address must be a loopback interface, got {}",
            addr.ip()
        ));
    }
    Ok(addr)
}

impl DaemonConfig {
    /// Resolve configuration from already-collected inputs and defaults.
    ///
    /// `default_config_path` is used only when `config_path` is not set; a
    /// config path that is explicitly requested but missing is an error, while
    /// an absent implicit config falls back to `default_data_dir`.
    pub fn resolve(
        env: EnvInputs,
        default_config_path: &Path,
        default_data_dir: &Path,
    ) -> Result<Self, DaemonConfigError> {
        let addr = parse_loopback(env.addr.as_deref().unwrap_or(DEFAULT_ADDR))
            .map_err(DaemonConfigError::Addr)?;
        let paths = Self::resolve_paths(&env, default_config_path, default_data_dir)?;
        Ok(Self {
            addr,
            data_dir: paths.data_dir,
            allowed_root: paths.allowed_root,
            worktrees_root: paths.worktrees_root,
        })
    }

    fn resolve_paths(
        env: &EnvInputs,
        default_config_path: &Path,
        default_data_dir: &Path,
    ) -> Result<ResolvedPaths, DaemonConfigError> {
        let (config_path, explicit) = match &env.config_path {
            Some(p) => (PathBuf::from(p), true),
            None => (default_config_path.to_path_buf(), false),
        };
        // A present configuration contributes the host roots and a storage
        // location regardless of an explicit data directory, so permissions are
        // never lost when both A2AD_DATA_DIR and A2A_CONFIG are set. An access
        // error is not an absence: a present but unreadable path never silently
        // switches the daemon to a different journal.
        let from_config = match config_path.try_exists() {
            Ok(true) => {
                let cfg =
                    a2a_core::config::load(&config_path).map_err(DaemonConfigError::Config)?;
                a2a_core::config::validate(&cfg).map_err(DaemonConfigError::Config)?;
                let workspace = cfg.workspace().map_err(DaemonConfigError::Config)?;
                Some((
                    PathBuf::from(&workspace.a2a).join(DAEMON_STATE_DIR),
                    PathBuf::from(&workspace.root),
                    PathBuf::from(&workspace.worktrees),
                ))
            }
            // An explicitly named config that is absent is an error, unless an
            // explicit data directory stands in for storage.
            Ok(false) if explicit && env.data_dir.is_none() => {
                return Err(DaemonConfigError::ConfigPathMissing(config_path));
            }
            Ok(false) => None,
            // An inaccessible config is tolerated only when a data directory is
            // given; otherwise it is a hard error, never a silent fallback.
            Err(_) if env.data_dir.is_some() => None,
            Err(e) => return Err(DaemonConfigError::ConfigPathInaccessible(config_path, e)),
        };

        // Storage: an explicit data directory wins, then a config-derived one,
        // then the local default.
        let data_dir = if let Some(dir) = &env.data_dir {
            PathBuf::from(dir)
        } else if let Some((data_dir, _, _)) = &from_config {
            data_dir.clone()
        } else {
            default_data_dir.to_path_buf()
        };
        let (allowed_root, worktrees_root) = match from_config {
            Some((_, root, worktrees)) => (Some(root), Some(worktrees)),
            None => (None, None),
        };
        Ok(ResolvedPaths {
            data_dir,
            allowed_root,
            worktrees_root,
        })
    }

    /// Resolve configuration from the process environment and current directory.
    pub fn resolve_from_env() -> Result<Self, DaemonConfigError> {
        let env = EnvInputs {
            addr: std::env::var("A2AD_ADDR").ok(),
            data_dir: std::env::var("A2AD_DATA_DIR").ok(),
            config_path: std::env::var("A2A_CONFIG").ok(),
        };
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let default_config_path = cwd.join(DEFAULT_CONFIG_RELATIVE);
        let default_data_dir = cwd.join(DEFAULT_LOCAL_STATE_DIR);
        Self::resolve(env, &default_config_path, &default_data_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-daemon-cfg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn explicit_data_dir_wins() {
        let env = EnvInputs {
            data_dir: Some("/tmp/explicit".into()),
            config_path: Some("/does/not/matter".into()),
            ..Default::default()
        };
        let cfg = DaemonConfig::resolve(env, Path::new("/none"), Path::new("/default")).unwrap();
        assert_eq!(cfg.data_dir, PathBuf::from("/tmp/explicit"));
    }

    #[test]
    fn absent_implicit_config_uses_default() {
        let env = EnvInputs::default();
        let cfg = DaemonConfig::resolve(
            env,
            Path::new("/no/such/config.yaml"),
            Path::new("/default-state"),
        )
        .unwrap();
        assert_eq!(cfg.data_dir, PathBuf::from("/default-state"));
    }

    #[test]
    fn explicit_missing_config_is_an_error() {
        let env = EnvInputs {
            config_path: Some("/no/such/config.yaml".into()),
            ..Default::default()
        };
        let err =
            DaemonConfig::resolve(env, Path::new("/unused"), Path::new("/default")).unwrap_err();
        assert!(matches!(err, DaemonConfigError::ConfigPathMissing(_)));
    }

    #[test]
    fn present_config_derives_data_dir_under_workspace_a2a_without_writing() {
        let dir = tempdir();
        let config_path = dir.join("config.yaml");
        let original = b"version: 1\nworkspace:\n  root: /ws\n  worktrees: /ws/wt\n  a2a: /ws/.a2a\n  workflows: /ws/.a2a/workflows\n";
        std::fs::write(&config_path, original).unwrap();
        let env = EnvInputs {
            config_path: Some(config_path.to_string_lossy().into()),
            ..Default::default()
        };
        let cfg = DaemonConfig::resolve(env, Path::new("/unused"), Path::new("/default")).unwrap();
        assert_eq!(
            cfg.data_dir,
            PathBuf::from("/ws/.a2a").join(DAEMON_STATE_DIR)
        );
        // The registry was read, not migrated: the file is unchanged.
        assert_eq!(std::fs::read(&config_path).unwrap(), original);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn present_config_loads_host_roots() {
        let dir = tempdir();
        let config_path = dir.join("config.yaml");
        std::fs::write(
            &config_path,
            b"version: 1\nworkspace:\n  root: /ws\n  worktrees: /ws/wt\n  a2a: /ws/.a2a\n  workflows: /ws/.a2a/workflows\n",
        )
        .unwrap();
        let env = EnvInputs {
            config_path: Some(config_path.to_string_lossy().into()),
            ..Default::default()
        };
        let cfg = DaemonConfig::resolve(env, Path::new("/unused"), Path::new("/default")).unwrap();
        assert_eq!(cfg.allowed_root, Some(PathBuf::from("/ws")));
        assert_eq!(cfg.worktrees_root, Some(PathBuf::from("/ws/wt")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn explicit_data_dir_with_present_config_keeps_storage_and_host_roots() {
        let dir = tempdir();
        let config_path = dir.join("config.yaml");
        std::fs::write(
            &config_path,
            b"version: 1\nworkspace:\n  root: /ws\n  worktrees: /ws/wt\n  a2a: /ws/.a2a\n  workflows: /ws/.a2a/workflows\n",
        )
        .unwrap();
        let env = EnvInputs {
            data_dir: Some("/tmp/explicit".into()),
            config_path: Some(config_path.to_string_lossy().into()),
            ..Default::default()
        };
        let cfg = DaemonConfig::resolve(env, Path::new("/unused"), Path::new("/default")).unwrap();
        // Storage keeps the explicit data directory; host roots come from config.
        assert_eq!(cfg.data_dir, PathBuf::from("/tmp/explicit"));
        assert_eq!(cfg.allowed_root, Some(PathBuf::from("/ws")));
        assert_eq!(cfg.worktrees_root, Some(PathBuf::from("/ws/wt")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn explicit_data_dir_has_no_host_roots() {
        let env = EnvInputs {
            data_dir: Some("/tmp/explicit".into()),
            ..Default::default()
        };
        let cfg = DaemonConfig::resolve(env, Path::new("/none"), Path::new("/default")).unwrap();
        assert_eq!(cfg.allowed_root, None);
        assert_eq!(cfg.worktrees_root, None);
    }

    #[test]
    fn invalid_present_config_is_rejected() {
        let dir = tempdir();
        let config_path = dir.join("config.yaml");
        // workspace present but not a mapping: a validation error.
        std::fs::write(&config_path, b"version: 1\nworkspace: 3\n").unwrap();
        let env = EnvInputs {
            config_path: Some(config_path.to_string_lossy().into()),
            ..Default::default()
        };
        let err =
            DaemonConfig::resolve(env, Path::new("/unused"), Path::new("/default")).unwrap_err();
        assert!(matches!(err, DaemonConfigError::Config(_)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn inaccessible_config_path_is_an_error_not_a_fallback() {
        let dir = tempdir();
        // A regular file used as a parent directory makes traversal fail with
        // ENOTDIR, which try_exists reports as an error rather than absence.
        let file = dir.join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        let config_path = file.join("config.yaml");
        let env = EnvInputs {
            config_path: Some(config_path.to_string_lossy().into()),
            ..Default::default()
        };
        let err =
            DaemonConfig::resolve(env, Path::new("/unused"), Path::new("/default")).unwrap_err();
        assert!(matches!(
            err,
            DaemonConfigError::ConfigPathInaccessible(_, _)
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_loopback_addr_is_rejected() {
        let env = EnvInputs {
            addr: Some("0.0.0.0:8787".into()),
            ..Default::default()
        };
        let err =
            DaemonConfig::resolve(env, Path::new("/none"), Path::new("/default")).unwrap_err();
        assert!(matches!(err, DaemonConfigError::Addr(_)));
    }
}
