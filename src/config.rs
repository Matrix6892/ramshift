use crate::Result;
use serde::Deserialize;
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub root: Option<PathBuf>,
    pub budget_bytes: Option<u64>,
}

pub fn absolute_env(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}
pub fn optional_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display()).into()),
    }
}

pub fn load() -> Result<Config> {
    let base = absolute_env("XDG_CONFIG_HOME")
        .or_else(|| absolute_env("HOME").map(|home| home.join(".config")))
        .ok_or("ramshift requires an absolute HOME or XDG_CONFIG_HOME")?;
    let path = base.join("ramshift/config.toml");
    let Some(text) = optional_text(&path)? else {
        return Ok(Config::default());
    };
    // The TOML diagnostic embeds the offending line. It may contain private data.
    let cfg: Config = toml::from_str(&text).map_err(|e| {
        let at = e.span().map_or(0, |span| span.start);
        let line = text.bytes().take(at).filter(|b| *b == b'\n').count() + 1;
        format!(
            "{} (line {line}): invalid config. Expected root (path) and/or budget_bytes (integer).",
            path.display()
        )
    })?;
    if cfg.budget_bytes == Some(0) || cfg.root.as_ref().is_some_and(|p| !p.is_absolute()) {
        return Err(format!(
            "{}: require positive budget_bytes and absolute root",
            path.display()
        )
        .into());
    }
    Ok(cfg)
}
