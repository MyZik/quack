use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Option names follow jane-php's config so existing `jane-openapi.conf.php` files keep working.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Config {
    pub openapi_file: PathBuf,
    pub namespace: String,
    pub directory: PathBuf,
    /// Adds Symfony Validator attributes to models and validates request/response models in the client.
    #[serde(default)]
    pub validation: bool,
    #[serde(default = "yes")]
    pub throw_unexpected_status_code: bool,
    /// Omit optional properties that are null in `toArray()`. Required nullable properties are always sent.
    #[serde(default = "yes")]
    pub skip_null_values: bool,
    /// PHP date format used to serialize `format: date-time`.
    #[serde(default = "date_format")]
    pub date_format: String,
    /// PHP date format used to serialize `format: date`.
    #[serde(default = "full_date_format")]
    pub full_date_format: String,
    /// Generate PHP enums for `enum` schemas; `false` keeps plain strings/ints with an `Assert\Choice` (jane behaviour).
    #[serde(default = "yes")]
    pub enum_classes: bool,
    #[serde(default = "client_class")]
    pub client_class: String,
    /// Default base URI of the client; falls back to the first `servers` entry.
    pub base_uri: Option<String>,
    #[serde(default)]
    pub include_tags: Vec<String>,
    #[serde(default)]
    pub exclude_tags: Vec<String>,
    #[serde(default)]
    pub exclude_operations: Vec<String>,
    /// Schema name => PHP class name.
    #[serde(default)]
    pub rename: HashMap<String, String>,
    /// Directory with template overrides (same file names as the built-in templates).
    pub templates: Option<PathBuf>,
    /// Shell commands run after generating, e.g. a formatter. `{directory}` is replaced by the output directory.
    #[serde(default)]
    pub post_generate: Vec<String>,
    #[serde(flatten)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

fn yes() -> bool {
    true
}
fn date_format() -> String {
    "Y-m-d\\TH:i:sP".into()
}
fn full_date_format() -> String {
    "Y-m-d".into()
}
fn client_class() -> String {
    "Client".into()
}

pub fn load(path: &Path) -> Result<Config> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let value: serde_json::Value = if ext == "php" {
        // PHP configs (like jane's) are evaluated by PHP itself, so __DIR__ and env lookups work.
        let out = Command::new("php")
            .args([
                "-r",
                "echo json_encode(require $argv[1], JSON_THROW_ON_ERROR);",
                "--",
            ])
            .arg(path)
            .output()
            .context("running php to read the config (is php on PATH?)")?;
        if !out.status.success() {
            bail!(
                "reading {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        serde_json::from_slice(&out.stdout)?
    } else {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_yaml::from_str(&text)?
    };
    let mut cfg: Config = serde_json::from_value(value)
        .with_context(|| format!("invalid config {}", path.display()))?;
    for key in cfg.unknown.keys() {
        eprintln!(
            "warning: ignoring unknown config option \"{key}\" in {}",
            path.display()
        );
    }
    let base = path.parent().unwrap_or(Path::new("."));
    cfg.openapi_file = base.join(&cfg.openapi_file);
    cfg.directory = base.join(&cfg.directory);
    cfg.templates = cfg.templates.map(|t| base.join(t));
    cfg.namespace = cfg.namespace.trim_matches('\\').to_string();
    for (option, value) in [
        ("namespace", &cfg.namespace),
        ("client-class", &cfg.client_class),
    ]
    .into_iter()
    .chain(cfg.rename.values().map(|v| ("rename", v)))
    {
        let segments: Vec<&str> = value.split('\\').collect();
        if segments.iter().any(|s| !is_identifier(s))
            || (option != "namespace" && segments.len() > 1)
        {
            bail!("invalid {option} \"{value}\" in {}", path.display());
        }
    }
    Ok(cfg)
}

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    #[test]
    fn identifiers() {
        assert!(super::is_identifier("Pets_2"));
        assert!(
            !super::is_identifier("")
                && !super::is_identifier("2Pets")
                && !super::is_identifier("Pe-ts")
        );
    }
}
