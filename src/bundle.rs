//! Inlines external `$ref`s (`other.yaml#/components/schemas/Pet`) into the root document.
//!
//! Each referenced value is copied once to `#/x-quack-external/<Name>` and the `$ref` is rewritten to
//! point there, so recursive and shared refs keep working like internal ones.

use crate::analyze::{load_file, unique};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const EXTERNAL: &str = "x-quack-external";

pub fn bundle(mut root: Value, path: &Path) -> Result<Value> {
    let root_path = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    let mut b = Bundler {
        root: root_path.clone(),
        docs: HashMap::new(),
        names: HashMap::new(),
        taken: HashSet::new(),
        out: Map::new(),
    };
    b.walk(&mut root, &root_path)?;
    if !b.out.is_empty()
        && let Some(obj) = root.as_object_mut()
    {
        obj.insert(EXTERNAL.into(), Value::Object(b.out));
    }
    Ok(root)
}

struct Bundler {
    root: PathBuf,
    docs: HashMap<PathBuf, Value>,
    /// (file, JSON pointer) => name under `x-quack-external`
    names: HashMap<(PathBuf, String), String>,
    taken: HashSet<String>,
    out: Map<String, Value>,
}

impl Bundler {
    fn walk(&mut self, v: &mut Value, file: &Path) -> Result<()> {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(r)) = m.get_mut("$ref") {
                    *r = self.target(r, file)?;
                }
                if let Some(Value::Object(mapping)) = m
                    .get_mut("discriminator")
                    .and_then(|d| d.get_mut("mapping"))
                {
                    for target in mapping.values_mut() {
                        // Plain values are schema names, everything else is a $ref.
                        if let Value::String(t) = target
                            && t.contains(['#', '/', '.'])
                        {
                            *t = self.target(t, file)?;
                        }
                    }
                }
                for (k, child) in m.iter_mut() {
                    if k != "$ref" {
                        self.walk(child, file)?;
                    }
                }
            }
            Value::Array(a) => {
                for child in a {
                    self.walk(child, file)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Turns a `$ref` found in `file` into a pointer into the bundled root document.
    fn target(&mut self, r: &str, file: &Path) -> Result<String> {
        let (loc, ptr) = r.split_once('#').unwrap_or((r, ""));
        if loc.contains("://") {
            bail!("remote $ref is not supported: {r}");
        }
        let target = if loc.is_empty() {
            file.to_path_buf()
        } else {
            let joined = file.parent().unwrap_or(Path::new(".")).join(loc);
            joined
                .canonicalize()
                .with_context(|| format!("resolving $ref {r} in {}", file.display()))?
        };
        if target == self.root {
            return Ok(format!("#{ptr}"));
        }
        let key = (target.clone(), ptr.to_string());
        if let Some(name) = self.names.get(&key) {
            return Ok(format!("#/{EXTERNAL}/{}", escape(name)));
        }
        let base = match ptr.rsplit('/').next().filter(|s| !s.is_empty()) {
            Some(seg) => seg.replace("~1", "/").replace("~0", "~"),
            None => target
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "External".into()),
        };
        let name = unique(&base, &mut self.taken);
        self.names.insert(key, name.clone());
        if !self.docs.contains_key(&target) {
            let doc = load_file(&target)?;
            self.docs.insert(target.clone(), doc);
        }
        let mut value = self.docs[&target]
            .pointer(ptr)
            .with_context(|| format!("unresolvable $ref {r} in {}", file.display()))?
            .clone();
        self.walk(&mut value, &target)?;
        self.out.insert(name.clone(), value);
        Ok(format!("#/{EXTERNAL}/{}", escape(&name)))
    }
}

fn escape(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}
