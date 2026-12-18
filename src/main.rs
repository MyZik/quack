mod analyze;
mod bundle;
mod config;
mod render;
mod ty;

use anyhow::{Context, Result};
use clap::Parser;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Generate PHP API clients and models from OpenAPI specs"
)]
enum Cli {
    /// Generate code for one or more config files (YAML, JSON or jane-style PHP).
    Generate {
        #[arg(short, long = "config-file", alias = "config", required = true)]
        config: Vec<PathBuf>,
    },
    /// Copy the built-in templates into a directory to customize them (see the `templates` option).
    Templates { directory: PathBuf },
}

fn main() -> Result<()> {
    match Cli::parse() {
        Cli::Generate { config } => {
            for path in config {
                generate(&path).with_context(|| format!("config {}", path.display()))?;
            }
        }
        Cli::Templates { directory } => {
            for (name, src) in render::TEMPLATES {
                let path = directory.join(name);
                std::fs::create_dir_all(path.parent().expect("template path has a parent"))?;
                std::fs::write(&path, src)?;
            }
            println!("Templates written to {}", directory.display());
        }
    }
    Ok(())
}

fn generate(path: &Path) -> Result<()> {
    let cfg = config::load(path)?;
    let spec = analyze::load_spec(&cfg.openapi_file)?;
    let api = analyze::analyze(&spec, &cfg)?;
    let (written, unchanged, deleted) = render::write(&api, &cfg)?;
    println!(
        "{}: {} models, {} enums, {} operations → {} ({written} written, {unchanged} unchanged, {deleted} deleted)",
        cfg.openapi_file.display(),
        api.models.len(),
        api.enums.len(),
        api.operations.len(),
        cfg.directory.display(),
    );
    // Commands run from the current working directory (the project root when called via Composer).
    let quoted = format!(
        "'{}'",
        cfg.directory.display().to_string().replace('\'', "'\\''")
    );
    for cmd in &cfg.post_generate {
        let cmd = cmd.replace("{directory}", &quoted);
        println!("> {cmd}");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .status()?;
        anyhow::ensure!(
            status.success(),
            "post-generate command failed ({status}): {cmd}"
        );
    }
    Ok(())
}
