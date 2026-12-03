//! The app's settings from the environment. Pure: the caller passes the
//! env lookup and home dir.
//!
//! The hook receiver is opt-in: it starts only when `STRATE_HOOK_PORT`
//! names a port, binding 127.0.0.1 there. `STRATE_HOOK_TOKEN`, when set,
//! is the bearer token every hook must carry (the README's hook snippet
//! sends the same variable). strate never edits Claude Code's settings.
//!
//! Cloud sessions are opt-in too (#178): `STRATE_CLOUD_ROSTER`, an issue as
//! `owner/repo#N`, is where the company director keeps its roster comment;
//! unset or empty leaves cloud off and fetches nothing.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use strate_core::cloud::{self, Source};
use strate_core::discovery::resolve_config_dir;
use strate_core::engine::Config;
use strate_core::github::{self, resolve_gh};
use strate_core::hooks::HookOptions;
use strate_core::registry::{cli_runner, resolve_claude};

pub const HOOK_PORT: &str = "STRATE_HOOK_PORT";
pub const HOOK_TOKEN: &str = "STRATE_HOOK_TOKEN";
pub const DB_PATH: &str = "STRATE_DB";
pub const CLOUD_ROSTER: &str = "STRATE_CLOUD_ROSTER";

#[derive(Debug, Clone)]
pub struct Settings {
    /// The Claude Code config dir.
    pub root: PathBuf,
    /// The `claude` binary; `None` leaves the registry off.
    pub claude: Option<PathBuf>,
    /// The `gh` binary; `None` makes every refresh record a per-repo error.
    pub gh: Option<PathBuf>,
    /// `Some` when the hook receiver is opted in.
    pub hooks: Option<HookOptions>,
    /// The issue holding the cloud roster; `None` leaves cloud off.
    pub cloud: Option<Source>,
}

impl Settings {
    pub fn from_env(
        env: impl Fn(&str) -> Option<OsString>,
        home: Option<PathBuf>,
    ) -> Result<Self, String> {
        let root = resolve_config_dir(env("CLAUDE_CONFIG_DIR"), home.clone())
            .ok_or("no home dir to find ~/.claude in, and CLAUDE_CONFIG_DIR is unset")?;
        Ok(Self {
            root,
            claude: resolve_claude(None, env("PATH"), home),
            gh: resolve_gh(env("PATH")),
            hooks: hook_options(env(HOOK_PORT), env(HOOK_TOKEN))?,
            cloud: cloud_source(env(CLOUD_ROSTER))?,
        })
    }

    /// The engine config for these settings with the store at `db`.
    pub fn engine(self, db: PathBuf) -> Config {
        let gh = |path: Option<PathBuf>| path.map_or_else(missing_gh, github::cli_runner);
        Config {
            registry: self.claude.map(cli_runner),
            cloud: self
                .cloud
                .map(|source| cloud::Options::new(source, gh(self.gh.clone()))),
            github: Some(gh(self.gh)),
            hooks: self.hooks,
            ..Config::new(self.root, db)
        }
    }
}

/// The runner when `gh` is not installed: every call fails, so a refresh
/// records the error per repo instead of silently doing nothing.
fn missing_gh() -> github::Runner {
    Box::new(|_| {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "gh not found on PATH",
        ))
    })
}

/// Where the store lives. `STRATE_DB` wins in any build and must be an
/// absolute path to a file in an existing directory. Otherwise debug builds
/// use `strate-dev.db` and release builds `strate.db` in `data`, so a dev
/// run never migrates the real store.
pub fn resolve_db(debug: bool, data: &Path, over: Option<OsString>) -> Result<PathBuf, String> {
    let Some(over) = over else {
        return Ok(data.join(if debug { "strate-dev.db" } else { "strate.db" }));
    };
    let path = PathBuf::from(over);
    let parent_exists = path.parent().is_some_and(Path::is_dir);
    if path.as_os_str().is_empty() || !path.is_absolute() || path.is_dir() || !parent_exists {
        return Err(format!(
            "{DB_PATH} must be an absolute path to a file in an existing directory, got {}",
            path.display()
        ));
    }
    Ok(path)
}

/// The roster source, when set: a bad value fails startup instead of
/// silently leaving cloud off.
fn cloud_source(value: Option<OsString>) -> Result<Option<Source>, String> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok_or_else(|| format!("{CLOUD_ROSTER} must be valid Unicode"))?
        .parse()
        .map(Some)
        .map_err(|e| format!("{CLOUD_ROSTER}: {e}"))
}

fn hook_options(
    port: Option<OsString>,
    token: Option<OsString>,
) -> Result<Option<HookOptions>, String> {
    let Some(port) = port.filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let port = port
        .to_str()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|&p| p != 0)
        .ok_or_else(|| format!("{HOOK_PORT} must be a port from 1 to 65535"))?;
    let token = token
        .filter(|t| !t.is_empty())
        .map(|t| {
            t.into_string()
                .map_err(|_| format!("{HOOK_TOKEN} must be valid Unicode"))
        })
        .transpose()?;
    Ok(Some(HookOptions {
        port,
        token,
        ..HookOptions::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |key| map.get(key).cloned()
    }

    fn home() -> Option<PathBuf> {
        Some(PathBuf::from("/home/u"))
    }

    #[test]
    fn hooks_are_off_by_default() {
        let settings = Settings::from_env(env(&[]), home()).expect("settings");
        assert!(settings.hooks.is_none());
        assert_eq!(settings.root, PathBuf::from("/home/u/.claude"));
        let empty = Settings::from_env(env(&[(HOOK_PORT, "")]), home()).expect("settings");
        assert!(empty.hooks.is_none());
    }

    #[test]
    fn a_hook_port_opts_in_with_an_optional_token() {
        let on = Settings::from_env(env(&[(HOOK_PORT, "47615")]), home()).expect("settings");
        let hooks = on.hooks.expect("opted in");
        assert_eq!((hooks.port, hooks.token), (47615, None));

        let with_token = Settings::from_env(
            env(&[(HOOK_PORT, " 47615 "), (HOOK_TOKEN, "lorem")]),
            home(),
        )
        .expect("settings");
        assert_eq!(
            with_token.hooks.and_then(|h| h.token).as_deref(),
            Some("lorem")
        );
    }

    #[test]
    fn a_bad_hook_port_is_an_error_not_a_silent_off() {
        for bad in ["0", "lorem", "70000", "-1"] {
            let err = Settings::from_env(env(&[(HOOK_PORT, bad)]), home()).expect_err(bad);
            assert!(err.contains(HOOK_PORT), "{err}");
        }
    }

    #[test]
    fn cloud_is_off_unless_a_roster_source_is_set() {
        let off = Settings::from_env(env(&[]), home()).expect("settings");
        assert_eq!(off.cloud, None);
        assert!(off.engine(PathBuf::from("/data/strate.db")).cloud.is_none());
        let empty = Settings::from_env(env(&[(CLOUD_ROSTER, "")]), home()).expect("settings");
        assert_eq!(empty.cloud, None);

        let on = Settings::from_env(env(&[(CLOUD_ROSTER, " lorem/ledger#7 ")]), home())
            .expect("settings");
        assert_eq!(
            on.cloud.as_ref().map(ToString::to_string).as_deref(),
            Some("lorem/ledger#7")
        );
        let mut cloud = on
            .engine(PathBuf::from("/data/strate.db"))
            .cloud
            .expect("opted in");
        assert_eq!(cloud.source.to_string(), "lorem/ledger#7");
        assert_eq!(cloud.every, Duration::from_secs(60));
        let err = (cloud.runner)(&[]).expect_err("no gh");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_bad_roster_source_is_an_error_naming_the_variable() {
        for bad in ["lorem", "lorem/ledger", "lorem/ledger#x"] {
            let err = Settings::from_env(env(&[(CLOUD_ROSTER, bad)]), home()).expect_err(bad);
            assert!(err.contains(CLOUD_ROSTER), "{err}");
        }
    }

    #[test]
    fn the_config_dir_follows_claude_config_dir_and_needs_a_home_otherwise() {
        let custom =
            Settings::from_env(env(&[("CLAUDE_CONFIG_DIR", "/cfg/alt")]), None).expect("settings");
        assert_eq!(custom.root, PathBuf::from("/cfg/alt"));
        assert!(Settings::from_env(env(&[]), None).is_err());
    }

    #[test]
    fn the_engine_config_debounces_to_four_hertz_and_polls_each_second() {
        let settings = Settings {
            root: PathBuf::from("/cfg"),
            claude: None,
            gh: None,
            hooks: None,
            cloud: None,
        };
        let config = settings.engine(PathBuf::from("/data/strate.db"));
        assert_eq!(config.debounce, Duration::from_millis(250));
        assert_eq!(config.poll.every, Duration::from_secs(1));
        assert!(config.registry.is_none());
        let mut gh = config
            .github
            .expect("always on, so a refresh records its error");
        let err = gh(&[]).expect_err("no gh");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(config.db, PathBuf::from("/data/strate.db"));
    }

    #[test]
    fn the_store_defaults_to_dev_in_debug_builds_and_prod_in_release() {
        let data = std::env::temp_dir();
        assert_eq!(
            resolve_db(true, &data, None).expect("debug"),
            data.join("strate-dev.db")
        );
        assert_eq!(
            resolve_db(false, &data, None).expect("release"),
            data.join("strate.db")
        );
    }

    #[test]
    fn strate_db_overrides_the_path_in_any_build() {
        let file = std::env::temp_dir().join("elsewhere.db");
        for debug in [true, false] {
            let got = resolve_db(
                debug,
                Path::new("/unused"),
                Some(file.clone().into_os_string()),
            );
            assert_eq!(got.expect("override"), file);
        }
    }

    #[test]
    fn a_bad_strate_db_is_an_error_naming_the_variable() {
        let tmp = std::env::temp_dir();
        let missing_parent = tmp.join("strate-no-such-dir-45").join("x.db");
        for bad in [
            OsString::new(),
            tmp.clone().into_os_string(),
            missing_parent.into_os_string(),
            OsString::from("relative.db"),
        ] {
            let err = resolve_db(true, &tmp, Some(bad.clone())).expect_err("bad");
            assert!(err.contains(DB_PATH), "{bad:?}: {err}");
        }
    }
}
