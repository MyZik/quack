//! Turns an OpenAPI document into render-ready models, enums and client operations.

use crate::config::Config;
use crate::ty::{IN_CLIENT, IN_MODEL, Ty, php_str, regex_literal};
use anyhow::{Context, Result, bail};
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const RESERVED: &[&str] = &[
    "abstract",
    "and",
    "array",
    "as",
    "bool",
    "break",
    "callable",
    "case",
    "catch",
    "class",
    "clone",
    "const",
    "continue",
    "declare",
    "default",
    "do",
    "echo",
    "else",
    "elseif",
    "empty",
    "enddeclare",
    "endfor",
    "endforeach",
    "endif",
    "endswitch",
    "endwhile",
    "enum",
    "eval",
    "exit",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "fn",
    "for",
    "foreach",
    "function",
    "global",
    "goto",
    "if",
    "implements",
    "include",
    "instanceof",
    "insteadof",
    "int",
    "interface",
    "isset",
    "iterable",
    "list",
    "match",
    "mixed",
    "namespace",
    "never",
    "new",
    "null",
    "object",
    "or",
    "parent",
    "print",
    "private",
    "protected",
    "public",
    "readonly",
    "require",
    "return",
    "self",
    "static",
    "string",
    "switch",
    "throw",
    "trait",
    "true",
    "try",
    "unset",
    "use",
    "var",
    "void",
    "while",
    "xor",
    "yield",
];

#[derive(Serialize)]
pub struct Field {
    pub key: String,
    pub var: String,
    pub decl: String,
    pub has_default: bool,
    pub doc: Vec<String>,
    pub attributes: Vec<String>,
    pub from_array: String,
    pub to_array: String,
    pub always: bool,
}

#[derive(Serialize)]
pub struct Model {
    pub class: String,
    pub doc: Vec<String>,
    pub fields: Vec<Field>,
    pub uses: Vec<String>,
}

#[derive(Serialize)]
pub struct Case {
    pub name: String,
    pub value: String,
}

#[derive(Serialize)]
pub struct EnumDef {
    pub class: String,
    pub doc: Vec<String>,
    pub backing: &'static str,
    pub cases: Vec<Case>,
}

#[derive(Serialize)]
pub struct Operation {
    pub name: String,
    pub doc: Vec<String>,
    pub params: Vec<String>,
    pub returns: String,
    pub body: Vec<String>,
}

#[derive(Serialize)]
pub struct Api {
    pub models: Vec<Model>,
    pub enums: Vec<EnumDef>,
    pub operations: Vec<Operation>,
    pub base_uri: Option<String>,
    pub uses: Vec<String>,
    /// The client needs the `cookieHeader()` / `multipartBody()` helpers.
    pub cookies: bool,
    pub multipart: bool,
}

struct TyInfo {
    ty: Ty,
    nullable: bool,
    constraints: Vec<String>,
}

impl TyInfo {
    fn mixed() -> Self {
        TyInfo {
            ty: Ty::Mixed,
            nullable: true,
            constraints: vec![],
        }
    }
}

struct Resp {
    order: u8,
    cond: Option<String>,
    ty: Option<Ty>,
    success: bool,
}

/// Loads the spec and inlines external `$ref`s.
pub fn load_spec(path: &Path) -> Result<Value> {
    crate::bundle::bundle(load_file(path)?, path)
}

pub fn load_file(path: &Path) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if path.extension().is_some_and(|e| e == "json") {
        return Ok(serde_json::from_str(&text)?);
    }
    yaml_to_json(
        serde_yaml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?,
    )
}

/// YAML allows non-string keys (`200:`), serde_json does not, so convert by hand.
fn yaml_to_json(v: serde_yaml::Value) -> Result<Value> {
    use serde_yaml::Value as Y;
    Ok(match v {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(b),
        Y::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.into(),
            (_, Some(u), _) => u.into(),
            (_, _, Some(f)) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
            _ => Value::Null,
        },
        Y::String(s) => Value::String(s),
        Y::Sequence(s) => Value::Array(s.into_iter().map(yaml_to_json).collect::<Result<_>>()?),
        Y::Mapping(m) => {
            let mut out = serde_json::Map::new();
            for (k, v) in m {
                let key = match k {
                    Y::String(s) => s,
                    Y::Number(n) => n.to_string(),
                    Y::Bool(b) => b.to_string(),
                    other => bail!("unsupported YAML key: {other:?}"),
                };
                out.insert(key, yaml_to_json(v)?);
            }
            Value::Object(out)
        }
        Y::Tagged(t) => yaml_to_json(t.value)?,
    })
}

pub fn analyze(root: &Value, cfg: &Config) -> Result<Api> {
    let mut g = Gen {
        root,
        cfg,
        refs: HashMap::new(),
        inline: HashMap::new(),
        classes: HashSet::new(),
        models: vec![],
        enums: vec![],
        uses_stream: false,
        uses_unexpected: false,
        uses_cookies: false,
        uses_multipart: false,
        depth: 0,
    };

    // Register every component class first so (recursive) $refs resolve while building.
    let mut todo = vec![];
    for base in ["components/schemas", crate::bundle::EXTERNAL] {
        let Some(schemas) = root.pointer(&format!("/{base}")).and_then(Value::as_object) else {
            continue;
        };
        for (name, s) in schemas {
            let is_enum = cfg.enum_classes && enum_backing(s).is_some();
            if !is_enum && !is_object_like(s) {
                continue; // aliases (string, array, map …) are inlined where referenced
            }
            let class = match cfg.rename.get(name) {
                Some(c) => g.reserve(c),
                None => g.class_name(name),
            };
            let r = format!("#/{base}/{}", name.replace('~', "~0").replace('/', "~1"));
            g.refs.insert(
                r,
                if is_enum {
                    Ty::Enum(class.clone())
                } else {
                    Ty::Model(class.clone())
                },
            );
            todo.push((class, is_enum, s));
        }
    }
    for (class, is_enum, s) in todo {
        if is_enum {
            g.build_enum(&class, s)
        } else {
            g.build_model(&class, s)?
        }
    }

    let mut operations = vec![];
    let mut used: HashSet<String> = [
        "__construct",
        "builduri",
        "scalar",
        "decodebody",
        "validate",
        "formencode",
        "formpairs",
        "cookieheader",
        "multipartbody",
    ]
    .map(String::from)
    .into();
    for (path, item) in root
        .get("paths")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let item = g.deref(item)?;
        let common = item
            .get("parameters")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for method in [
            "get", "put", "post", "delete", "patch", "head", "options", "trace",
        ] {
            let Some(op) = item.get(method) else { continue };
            if !g.selected(op) {
                continue;
            }
            operations.push(
                g.operation(path, method, op, common, &mut used)
                    .with_context(|| format!("{} {path}", method.to_uppercase()))?,
            );
        }
    }

    let base_uri = cfg
        .base_uri
        .clone()
        .or_else(|| server_url(root))
        .map(|u| php_str(u.trim_end_matches('/')));
    let ns = &cfg.namespace;
    let mut uses: Vec<String> = [
        "Psr\\Http\\Client\\ClientExceptionInterface",
        "Psr\\Http\\Client\\ClientInterface",
        "Psr\\Http\\Message\\RequestFactoryInterface",
        "Psr\\Http\\Message\\ResponseInterface",
        "Psr\\Http\\Message\\StreamFactoryInterface",
    ]
    .map(String::from)
    .into();
    uses.push(format!("{ns}\\Exception\\ApiException"));
    if g.uses_unexpected {
        uses.push(format!("{ns}\\Exception\\UnexpectedStatusCodeException"));
    }
    if g.uses_stream {
        uses.push("Psr\\Http\\Message\\StreamInterface".into());
    }
    if cfg.validation {
        uses.push(format!("{ns}\\Exception\\ValidationException"));
        uses.push("Symfony\\Component\\Validator\\Validator\\ValidatorInterface".into());
    }
    for (prefix, sub) in [(IN_CLIENT.model, "Model"), (IN_CLIENT.enumeration, "Enum")] {
        let mentions = |s: &String| s.contains(prefix);
        if operations.iter().any(|o| {
            o.params.iter().chain(&o.body).chain(&o.doc).any(mentions) || o.returns.contains(prefix)
        }) {
            uses.push(format!("{ns}\\{sub}"));
        }
    }
    uses.sort();

    Ok(Api {
        models: g.models,
        enums: g.enums,
        operations,
        base_uri,
        uses,
        cookies: g.uses_cookies,
        multipart: g.uses_multipart,
    })
}

fn server_url(root: &Value) -> Option<String> {
    let server = root.pointer("/servers/0")?;
    let mut url = server.get("url")?.as_str()?.to_string();
    for (k, v) in server
        .get("variables")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if let Some(d) = v.get("default").and_then(Value::as_str) {
            url = url.replace(&format!("{{{k}}}"), d);
        }
    }
    Some(url)
}

struct Gen<'a> {
    root: &'a Value,
    cfg: &'a Config,
    /// component $ref => class type
    refs: HashMap<String, Ty>,
    /// inline schema (by address) => generated class, so a schema reused via an alias yields one class
    inline: HashMap<*const Value, Ty>,
    classes: HashSet<String>,
    models: Vec<Model>,
    enums: Vec<EnumDef>,
    uses_stream: bool,
    uses_unexpected: bool,
    uses_cookies: bool,
    uses_multipart: bool,
    depth: usize,
}

impl<'a> Gen<'a> {
    fn pointer(&self, r: &str) -> Result<&'a Value> {
        let p = r
            .strip_prefix('#')
            .with_context(|| format!("external $ref is not supported: {r}"))?;
        self.root
            .pointer(p)
            .with_context(|| format!("unresolvable $ref: {r}"))
    }

    fn deref(&self, mut v: &'a Value) -> Result<&'a Value> {
        for _ in 0..32 {
            match v.get("$ref").and_then(Value::as_str) {
                Some(r) => v = self.pointer(r)?,
                None => return Ok(v),
            }
        }
        bail!("$ref chain too deep")
    }

    fn reserve(&mut self, base: &str) -> String {
        unique(base, &mut self.classes)
    }

    fn class_name(&mut self, raw: &str) -> String {
        let mut base = ident(&raw.to_upper_camel_case(), "Model");
        if RESERVED.contains(&base.to_lowercase().as_str()) {
            base.push_str("Model");
        }
        self.reserve(&base)
    }

    fn selected(&self, op: &Value) -> bool {
        let tags: Vec<&str> = op
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let id = op.get("operationId").and_then(Value::as_str).unwrap_or("");
        let has = |list: &[String]| tags.iter().any(|t| list.iter().any(|x| x == t));
        (self.cfg.include_tags.is_empty() || has(&self.cfg.include_tags))
            && !has(&self.cfg.exclude_tags)
            && !self.cfg.exclude_operations.iter().any(|x| x == id)
    }

    fn schema_ty(&mut self, s: &'a Value, ctx: &str) -> Result<TyInfo> {
        if let Some(r) = s.get("$ref").and_then(Value::as_str) {
            let target = self.pointer(r)?;
            if let Some(ty) = self.refs.get(r) {
                return Ok(TyInfo {
                    ty: ty.clone(),
                    nullable: is_nullable(target),
                    constraints: vec![],
                });
            }
            self.depth += 1;
            if self.depth > 64 {
                bail!("recursive schema alias at {r}");
            }
            let info = self.schema_ty(target, ctx);
            self.depth -= 1;
            return info;
        }
        let nullable = is_nullable(s);
        if let Some(all) = s.get("allOf").and_then(Value::as_array)
            && all.len() == 1
            && s.get("properties").is_none()
        {
            let mut info = self.schema_ty(&all[0], ctx)?;
            info.nullable |= nullable;
            return Ok(info);
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(variants) = s.get(key).and_then(Value::as_array) {
                let non_null: Vec<&'a Value> =
                    variants.iter().filter(|v| !is_null_schema(v)).collect();
                let nullable = nullable || non_null.len() < variants.len();
                if non_null.len() == 1 {
                    let mut info = self.schema_ty(non_null[0], ctx)?;
                    info.nullable |= nullable;
                    return Ok(info);
                }
                let ty = match self.discriminated(s, &non_null) {
                    Some(ty) => Some(ty),
                    None => self.scalar_union(&non_null)?,
                };
                // Models without a discriminator cannot be told apart reliably, so they stay mixed.
                return Ok(match ty {
                    Some(ty) => TyInfo {
                        ty,
                        nullable,
                        constraints: vec![],
                    },
                    None => TyInfo::mixed(),
                });
            }
        }
        if let Some(backing) = enum_backing(s) {
            if self.cfg.enum_classes {
                let ty = self.inline_class(s, ctx, true)?;
                return Ok(TyInfo {
                    ty,
                    nullable,
                    constraints: vec![],
                });
            }
            let values: Vec<String> = enum_values(s).iter().map(|v| php_literal(v)).collect();
            let ty = if backing == "int" { Ty::Int } else { Ty::Str };
            return Ok(TyInfo {
                ty,
                nullable,
                constraints: vec![format!("Assert\\Choice([{}])", values.join(", "))],
            });
        }
        if is_object_like(s) {
            let ty = self.inline_class(s, ctx, false)?;
            return Ok(TyInfo {
                ty,
                nullable,
                constraints: vec![],
            });
        }

        let mut c = vec![];
        let ty = match type_of(s) {
            Some("string") => match s.get("format").and_then(Value::as_str) {
                Some("date-time") => Ty::DateTime,
                Some("date") => Ty::Date,
                Some("binary") => Ty::Binary,
                format => {
                    push_args(
                        &mut c,
                        "Length",
                        &[("min", s.get("minLength")), ("max", s.get("maxLength"))],
                    );
                    if let Some(p) = s.get("pattern").and_then(Value::as_str) {
                        c.push(format!(
                            "Assert\\Regex(pattern: {})",
                            php_str(&regex_literal(p))
                        ));
                    }
                    match format {
                        Some("email") => c.push("Assert\\Email".into()),
                        Some("uuid") => c.push("Assert\\Uuid".into()),
                        _ => {}
                    }
                    Ty::Str
                }
            },
            Some(t @ ("integer" | "number")) => {
                number_constraints(s, &mut c);
                if t == "integer" { Ty::Int } else { Ty::Float }
            }
            Some("boolean") => Ty::Bool,
            Some("array") => {
                let item = match s.get("items") {
                    Some(i) => self.schema_ty(i, &format!("{ctx}Item"))?,
                    None => TyInfo::mixed(),
                };
                push_args(
                    &mut c,
                    "Count",
                    &[("min", s.get("minItems")), ("max", s.get("maxItems"))],
                );
                if s.get("uniqueItems") == Some(&Value::Bool(true)) {
                    c.push("Assert\\Unique".into());
                }
                if !item.constraints.is_empty() {
                    let inner: Vec<String> = item
                        .constraints
                        .iter()
                        .map(|x| format!("new {x}"))
                        .collect();
                    c.push(format!("Assert\\All([{}])", inner.join(", ")));
                }
                Ty::List(Box::new(item.ty))
            }
            t @ (Some("object") | None) => match s.get("additionalProperties") {
                Some(ap) if ap.is_object() => {
                    Ty::Map(Box::new(self.schema_ty(ap, &format!("{ctx}Value"))?.ty))
                }
                _ if t.is_some() => Ty::Map(Box::new(Ty::Mixed)),
                _ => Ty::Mixed,
            },
            Some(_) => Ty::Mixed,
        };
        // Enums that cannot be backed PHP enums (floats, mixed types) are checked by validation.
        let values = enum_values(s);
        if !values.is_empty() {
            let values: Vec<String> = values.iter().map(|v| php_literal(v)).collect();
            c.push(format!("Assert\\Choice([{}])", values.join(", ")));
        }
        let nullable = nullable || ty == Ty::Mixed;
        Ok(TyInfo {
            ty,
            nullable,
            constraints: c,
        })
    }

    /// Union of models picked by `discriminator.propertyName`; `None` if a variant is no model.
    fn discriminated(&self, s: &Value, variants: &[&Value]) -> Option<Ty> {
        let d = s.get("discriminator")?;
        let prop = d.get("propertyName")?.as_str()?;
        let model = |r: &str| match self.refs.get(r) {
            Some(Ty::Model(c)) => Some(c.clone()),
            _ => None,
        };
        let mut cases = vec![];
        let mut mapped = HashSet::new();
        for (value, target) in d
            .get("mapping")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let target = target.as_str()?;
            let r = if target.starts_with('#') {
                target.to_string()
            } else {
                format!(
                    "#/components/schemas/{}",
                    target.replace('~', "~0").replace('/', "~1")
                )
            };
            cases.push((value.clone(), model(&r)?));
            mapped.insert(r);
        }
        // Variants without a mapping entry use their schema name as value.
        for v in variants {
            let r = v.get("$ref")?.as_str()?;
            if !mapped.contains(r) {
                let name = r.rsplit('/').next()?.replace("~1", "/").replace("~0", "~");
                cases.push((name, model(r)?));
            }
        }
        (!cases.is_empty()).then(|| Ty::OneOf {
            prop: prop.into(),
            cases,
        })
    }

    /// Union of plain scalar types like `string|int`; `None` if a variant is anything else.
    fn scalar_union(&self, variants: &[&'a Value]) -> Result<Option<Ty>> {
        let mut tys = vec![];
        for v in variants {
            let v = self.deref(v)?;
            if ["enum", "oneOf", "anyOf", "allOf"]
                .iter()
                .any(|k| v.get(k).is_some())
                || is_object_like(v)
            {
                return Ok(None);
            }
            let ty = match (type_of(v), v.get("format").and_then(Value::as_str)) {
                (Some("string"), Some("date" | "date-time" | "binary")) => return Ok(None),
                (Some("string"), _) => Ty::Str,
                (Some("integer"), _) => Ty::Int,
                (Some("number"), _) => Ty::Float,
                (Some("boolean"), _) => Ty::Bool,
                _ => return Ok(None),
            };
            if !tys.contains(&ty) {
                tys.push(ty);
            }
        }
        Ok(match tys.len() {
            0 => None,
            1 => tys.pop(),
            _ => Some(Ty::Union(tys)),
        })
    }

    fn inline_class(&mut self, s: &'a Value, ctx: &str, is_enum: bool) -> Result<Ty> {
        if let Some(ty) = self.inline.get(&(s as *const Value)) {
            return Ok(ty.clone());
        }
        let class = self.class_name(ctx);
        let ty = if is_enum {
            Ty::Enum(class.clone())
        } else {
            Ty::Model(class.clone())
        };
        self.inline.insert(s, ty.clone());
        if is_enum {
            self.build_enum(&class, s);
        } else {
            self.build_model(&class, s)?;
        }
        Ok(ty)
    }

    fn collect(
        &self,
        s: &'a Value,
        props: &mut IndexMap<String, &'a Value>,
        req: &mut HashSet<String>,
    ) -> Result<()> {
        let s = self.deref(s)?;
        for part in s
            .get("allOf")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.collect(part, props, req)?;
        }
        for (k, v) in s
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            props.insert(k.clone(), v);
        }
        for r in s
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            req.insert(r.to_string());
        }
        Ok(())
    }

    fn build_model(&mut self, class: &str, s: &'a Value) -> Result<()> {
        let mut props = IndexMap::new();
        let mut req = HashSet::new();
        self.collect(s, &mut props, &mut req)?;
        let mut vars: HashSet<String> = ["this".to_string()].into();
        let mut fields = vec![];
        let mut uses = std::collections::BTreeSet::new();
        for (name, ps) in props {
            let info = self.schema_ty(ps, &format!("{class}{}", name.to_upper_camel_case()))?;
            for e in info.ty.enums() {
                uses.insert(format!("{}\\Enum\\{e}", self.cfg.namespace));
            }
            let required = req.contains(&name);
            let maybe_null = !required || info.nullable;
            let var = unique(&ident(&name.to_lower_camel_case(), "p"), &mut vars);
            let key = php_str(&name);
            let src = format!("$data[{key}]");
            // `new DateTimeImmutable('')` would silently mean "now", so empty date strings count as missing.
            let is_date = matches!(info.ty, Ty::DateTime | Ty::Date);
            let from_array = if required && !info.nullable {
                let missing = php_str(&format!("Missing required property \"{name}\" in {class}."));
                let value = if is_date {
                    format!("({src} ?? '') ?:")
                } else {
                    format!("{src} ??")
                };
                info.ty.decode(
                    &format!("{value} throw new \\UnexpectedValueException({missing})"),
                    IN_MODEL,
                )
            } else if info.ty.identity() {
                format!("{src} ?? null")
            } else if is_date {
                format!(
                    "isset({src}) && '' !== {src} ? {} : null",
                    info.ty.decode(&src, IN_MODEL)
                )
            } else {
                format!("isset({src}) ? {} : null", info.ty.decode(&src, IN_MODEL))
            };
            let always = required || !self.cfg.skip_null_values;
            let to_array = info.ty.encode(
                &format!("$this->{var}"),
                maybe_null && always,
                IN_MODEL,
                self.cfg,
            );

            let target = self.deref(ps)?;
            let desc = ps
                .get("description")
                .or(target.get("description"))
                .and_then(Value::as_str);
            let mut doc = doc_lines(desc);
            if ps.get("deprecated") == Some(&Value::Bool(true)) {
                doc.push("@deprecated".into());
            }
            if info.ty.is_array() {
                doc.push(format!(
                    "@var {}{}",
                    info.ty.doc(IN_MODEL),
                    if maybe_null { "|null" } else { "" }
                ));
            }
            let mut attributes = vec![];
            if self.cfg.validation {
                attributes = info.constraints;
                if info.ty.has_model() {
                    attributes.push("Assert\\Valid".into());
                }
            }
            fields.push(Field {
                key,
                decl: if maybe_null {
                    info.ty.nullable_decl(IN_MODEL)
                } else {
                    info.ty.decl(IN_MODEL)
                },
                var,
                has_default: !required,
                doc,
                attributes,
                from_array,
                to_array,
                always,
            });
        }
        // Optional parameters must come after required ones.
        fields.sort_by_key(|f| f.has_default);
        if fields.iter().any(|f| !f.attributes.is_empty()) {
            uses.insert("Symfony\\Component\\Validator\\Constraints as Assert".into());
        }
        let doc = doc_lines(self.deref(s)?.get("description").and_then(Value::as_str));
        self.models.push(Model {
            class: class.into(),
            doc,
            fields,
            uses: uses.into_iter().collect(),
        });
        Ok(())
    }

    fn build_enum(&mut self, class: &str, s: &Value) {
        let backing = enum_backing(s).expect("caller checked enum_backing");
        let mut names = HashSet::new();
        let cases = enum_values(s)
            .into_iter()
            .map(|v| {
                let value = php_literal(v);
                let raw = match v {
                    Value::String(x) => x.to_upper_camel_case(),
                    other => format!("Value{}", other.to_string().replace('-', "Minus")),
                };
                let mut base = ident(&raw, "Value");
                if base.eq_ignore_ascii_case("class") {
                    base.push('_');
                }
                Case {
                    name: unique(&base, &mut names),
                    value,
                }
            })
            .collect();
        let doc = doc_lines(s.get("description").and_then(Value::as_str));
        self.enums.push(EnumDef {
            class: class.into(),
            doc,
            backing,
            cases,
        });
    }

    fn operation(
        &mut self,
        path: &str,
        method: &str,
        op: &'a Value,
        common: &'a [Value],
        used: &mut HashSet<String>,
    ) -> Result<Operation> {
        let raw = op
            .get("operationId")
            .and_then(Value::as_str)
            .map_or_else(|| format!("{method} {path}"), String::from);
        let name = unique(&ident(&raw.to_lower_camel_case(), "op"), used);
        let ctx = name.to_upper_camel_case();
        let cfg = self.cfg;

        let mut params: IndexMap<(String, String), &'a Value> = IndexMap::new();
        let own = op
            .get("parameters")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for p in common.iter().chain(own) {
            let p = self.deref(p)?;
            let field = |k: &str| {
                p.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            params.insert((field("in"), field("name")), p);
        }

        let (mut required_sig, mut optional_sig, mut param_docs) = (vec![], vec![], vec![]);
        let (mut replacements, mut query, mut headers, mut cookies) =
            (vec![], vec![], vec![], vec![]);
        // locals of the generated method body must not be shadowed by parameters
        let mut vars: HashSet<String> = [
            "this", "request", "response", "status", "cookie", "boundary",
        ]
        .map(String::from)
        .into();
        for ((loc, pname), p) in &params {
            if !matches!(loc.as_str(), "path" | "query" | "header" | "cookie") {
                continue;
            }
            let required = loc == "path" || p.get("required") == Some(&Value::Bool(true));
            let info = match p.get("schema") {
                Some(s) => self.schema_ty(s, &format!("{ctx}{}", pname.to_upper_camel_case()))?,
                None => TyInfo::mixed(),
            };
            let nullable = !required || info.nullable;
            let var = unique(&ident(&pname.to_lower_camel_case(), "p"), &mut vars);
            push_param(
                &mut required_sig,
                &mut optional_sig,
                &mut param_docs,
                &info.ty,
                &var,
                required,
                nullable,
            );
            let value = format!("${var}");
            match loc.as_str() {
                "path" => replacements.push(format!(
                    "{} => rawurlencode(self::scalar({}))",
                    php_str(&format!("{{{pname}}}")),
                    info.ty.encode(&value, nullable, IN_CLIENT, cfg)
                )),
                // Objects become name[key]=value (deepObject), see buildUri().
                "query" => query.push(format!(
                    "{} => {}",
                    php_str(pname),
                    info.ty.encode(&value, nullable, IN_CLIENT, cfg)
                )),
                "cookie" => cookies.push(format!(
                    "{} => {}",
                    php_str(pname),
                    info.ty.encode(&value, nullable, IN_CLIENT, cfg)
                )),
                _ => {
                    let set = format!(
                        "$request = $request->withHeader({}, self::scalar({}));",
                        php_str(pname),
                        info.ty.encode(&value, false, IN_CLIENT, cfg)
                    );
                    guarded(&mut headers, nullable, &var, vec![set]);
                }
            }
        }

        let mut body = vec![];
        let mut validates = false;
        if let Some(rb) = op.get("requestBody") {
            let rb = self.deref(rb)?;
            let required = rb.get("required") == Some(&Value::Bool(true));
            let content = rb.get("content").and_then(Value::as_object);
            let var = unique("body", &mut vars);
            // Preferred media type: JSON, then form, then multipart; anything else is passed through.
            let structured = content.and_then(|c| {
                [is_json, is_form, is_multipart]
                    .iter()
                    .find_map(|matches| c.iter().find(|(ct, _)| matches(ct)))
            });
            let mut typed = None;
            if let Some((ct, media)) = structured {
                let info = match media.get("schema") {
                    Some(s) => self.schema_ty(s, &format!("{ctx}Request"))?,
                    None => TyInfo::mixed(),
                };
                // Form and multipart need named fields, i.e. an object.
                if is_json(ct) || matches!(info.ty, Ty::Model(_) | Ty::Map(_)) {
                    typed = Some((ct, info));
                }
            }
            if let Some((ct, info)) = typed {
                let nullable = !required || info.nullable;
                push_param(
                    &mut required_sig,
                    &mut optional_sig,
                    &mut param_docs,
                    &info.ty,
                    &var,
                    required,
                    nullable,
                );
                let mut lines = vec![];
                if cfg.validation && info.ty.has_model() {
                    validates = true;
                    lines.push(format!("$this->validate(${var});"));
                }
                let mut encoded = info.ty.encode(&format!("${var}"), false, IN_CLIENT, cfg);
                if matches!(info.ty, Ty::Map(_)) && !is_json(ct) {
                    encoded = format!("(array) {encoded}"); // empty maps encode as stdClass
                }
                // One call per statement: long chains are not formatted stably by mago.
                if is_multipart(ct) {
                    self.uses_multipart = true;
                    self.uses_stream = true;
                    lines.push("$boundary = bin2hex(random_bytes(16));".into());
                    lines.push(format!(
                        "$request = $request->withHeader('Content-Type', {} . $boundary);",
                        php_str(&format!("{ct}; boundary="))
                    ));
                    lines.push(format!(
                        "$request = $request->withBody($this->streamFactory->createStream(self::multipartBody($boundary, {encoded})));"
                    ));
                } else {
                    lines.push(format!(
                        "$request = $request->withHeader('Content-Type', {});",
                        php_str(ct)
                    ));
                    let payload = if is_json(ct) {
                        format!("json_encode({encoded}, \\JSON_THROW_ON_ERROR)")
                    } else {
                        format!("self::formEncode({encoded})")
                    };
                    lines.push(format!(
                        "$request = $request->withBody($this->streamFactory->createStream({payload}));"
                    ));
                }
                guarded(&mut body, nullable && info.ty != Ty::Mixed, &var, lines);
            } else if let Some((ct, _)) = content.and_then(|c| c.iter().next()) {
                // Other media types (binary, text …) are passed through pre-encoded.
                self.uses_stream = true;
                let decl = if required {
                    "StreamInterface|string"
                } else {
                    "StreamInterface|string|null"
                };
                if required {
                    required_sig.push(format!("{decl} ${var}"));
                } else {
                    optional_sig.push(format!("{decl} ${var} = null"));
                }
                let lines = vec![
                    format!(
                        "$request = $request->withHeader('Content-Type', {});",
                        php_str(ct)
                    ),
                    format!(
                        "$request = $request->withBody(\\is_string(${var}) ? $this->streamFactory->createStream(${var}) : ${var});"
                    ),
                ];
                guarded(&mut body, !required, &var, lines);
            }
        }

        let responses = op.get("responses").and_then(Value::as_object);
        let has_2xx = responses
            .into_iter()
            .flatten()
            .any(|(c, _)| c.starts_with('2'));
        let mut resps = vec![];
        let mut accepts_json = false;
        for (code, r) in responses.into_iter().flatten() {
            let r = self.deref(r)?;
            let schema = r
                .get("content")
                .and_then(Value::as_object)
                .and_then(|c| c.iter().find(|(ct, _)| is_json(ct)))
                .and_then(|(_, m)| m.get("schema"));
            let success = code.starts_with('2') || (code == "default" && !has_2xx);
            let type_name = if success {
                format!("{ctx}Response")
            } else {
                format!("{ctx}Error{}", code.to_upper_camel_case())
            };
            let ty = match schema {
                Some(s) => {
                    accepts_json = true;
                    Some(self.schema_ty(s, &type_name)?.ty)
                }
                None => None,
            };
            let (order, cond) = status_cond(code)?;
            resps.push(Resp {
                order,
                cond,
                ty,
                success,
            });
        }
        resps.sort_by_key(|r| r.order);

        let success_tys: Vec<&Option<Ty>> =
            resps.iter().filter(|r| r.success).map(|r| &r.ty).collect();
        let typed: Vec<&Ty> = success_tys.iter().filter_map(|t| t.as_ref()).collect();
        let ret = match typed.first() {
            None => None,
            Some(first) if typed.iter().all(|t| t == first) => Some((*first).clone()),
            Some(_) => Some(Ty::Mixed),
        };
        let has_default = resps.iter().any(|r| r.cond.is_none());
        let returns_null = ret.is_some()
            && ((!cfg.throw_unexpected_status_code && !has_default)
                || success_tys.iter().any(|t| t.is_none()));
        let returns = match &ret {
            None => "void".to_string(),
            Some(t) if returns_null => t.nullable_decl(IN_CLIENT),
            Some(t) => t.decl(IN_CLIENT),
        };

        let stmt = |r: &Resp, validates: &mut bool| -> String {
            let decoded =
                r.ty.as_ref()
                    .map(|t| t.decode("$this->decodeBody($response)", IN_CLIENT));
            match (r.success, decoded) {
                (true, Some(d)) if cfg.validation && r.ty.as_ref().is_some_and(Ty::has_model) => {
                    *validates = true;
                    format!("return $this->validate({d});")
                }
                (true, Some(d)) => format!("return {d};"),
                (true, None) if ret.is_some() => "return null;".into(),
                (true, None) => "return;".into(),
                (false, Some(d)) => format!("throw new ApiException($response, {d});"),
                (false, None) => "throw new ApiException($response);".into(),
            }
        };

        let mut uri = php_str(path);
        if !replacements.is_empty() {
            uri = format!("strtr({uri}, [{}])", replacements.join(", "));
        }
        let uri = if query.is_empty() {
            format!("$this->buildUri({uri})")
        } else {
            format!("$this->buildUri({uri}, [{}])", query.join(", "))
        };
        let mut lines = vec![format!(
            "$request = $this->requestFactory->createRequest({}, {uri});",
            php_str(&method.to_uppercase())
        )];
        lines.extend(headers);
        if !cookies.is_empty() {
            self.uses_cookies = true;
            lines.push(format!(
                "$cookie = self::cookieHeader([{}]);",
                cookies.join(", ")
            ));
            lines.push("if ('' !== $cookie) {".into());
            lines.push("    $request = $request->withHeader('Cookie', $cookie);".into());
            lines.push("}".into());
        }
        if accepts_json {
            lines.push("$request = $request->withHeader('Accept', 'application/json');".into());
        }
        lines.extend(body);
        lines.push("$response = $this->httpClient->sendRequest($request);".into());
        if resps.iter().any(|r| r.cond.is_some()) {
            lines.push("$status = $response->getStatusCode();".into());
        }
        for r in resps.iter().filter(|r| r.cond.is_some()) {
            lines.push(String::new());
            lines.push(format!("if ({}) {{", r.cond.as_deref().unwrap_or_default()));
            lines.push(format!("    {}", stmt(r, &mut validates)));
            lines.push("}".into());
        }
        if let Some(r) = resps.iter().find(|r| r.cond.is_none()) {
            lines.push(String::new());
            lines.push(stmt(r, &mut validates));
        } else if cfg.throw_unexpected_status_code {
            self.uses_unexpected = true;
            lines.push(String::new());
            lines.push("throw new UnexpectedStatusCodeException($response);".into());
        } else if ret.is_some() {
            lines.push(String::new());
            lines.push("return null;".into());
        }

        let mut doc = vec![];
        let summary = op.get("summary").and_then(Value::as_str);
        let description = op.get("description").and_then(Value::as_str);
        doc.extend(doc_lines(summary));
        if description.is_some() && description != summary {
            if !doc.is_empty() {
                doc.push(String::new());
            }
            doc.extend(doc_lines(description));
        }
        if op.get("deprecated") == Some(&Value::Bool(true)) {
            doc.push("@deprecated".into());
        }
        if !doc.is_empty() {
            doc.push(String::new());
        }
        doc.extend(param_docs);
        if let Some(t) = ret.as_ref().filter(|t| t.is_array()) {
            doc.push(format!(
                "@return {}{}",
                t.doc(IN_CLIENT),
                if returns_null { "|null" } else { "" }
            ));
        }
        doc.push("@throws ApiException".into());
        if validates {
            doc.push("@throws ValidationException".into());
        }
        doc.push("@throws ClientExceptionInterface".into());

        required_sig.extend(optional_sig);
        Ok(Operation {
            name,
            doc,
            params: required_sig,
            returns,
            body: lines,
        })
    }
}

fn push_param(
    required_sig: &mut Vec<String>,
    optional_sig: &mut Vec<String>,
    docs: &mut Vec<String>,
    ty: &Ty,
    var: &str,
    required: bool,
    nullable: bool,
) {
    let decl = if nullable {
        ty.nullable_decl(IN_CLIENT)
    } else {
        ty.decl(IN_CLIENT)
    };
    if required {
        required_sig.push(format!("{decl} ${var}"));
    } else {
        optional_sig.push(format!("{decl} ${var} = null"));
    }
    if ty.is_array() {
        docs.push(format!(
            "@param {}{} ${var}",
            ty.doc(IN_CLIENT),
            if nullable { "|null" } else { "" }
        ));
    }
}

/// Appends `lines`, wrapped in a null check of `$var` when it is nullable.
fn guarded(out: &mut Vec<String>, nullable: bool, var: &str, lines: Vec<String>) {
    if !nullable {
        out.extend(lines);
        return;
    }
    out.push(format!("if (null !== ${var}) {{"));
    out.extend(lines.into_iter().map(|l| format!("    {l}")));
    out.push("}".into());
}

/// Sort order (exact codes, ranges, default) and PHP condition on `$status`.
fn status_cond(code: &str) -> Result<(u8, Option<String>)> {
    let b = code.as_bytes();
    if code == "default" {
        Ok((2, None))
    } else if b.len() == 3 && b.iter().all(u8::is_ascii_digit) {
        Ok((0, Some(format!("{code} === $status"))))
    } else if b.len() == 3 && b[0].is_ascii_digit() && code[1..].eq_ignore_ascii_case("xx") {
        let d = b[0] - b'0';
        Ok((
            1,
            Some(format!("$status >= {d}00 && $status < {}00", d + 1)),
        ))
    } else {
        bail!("invalid response status code \"{code}\"")
    }
}

fn number_constraints(s: &Value, c: &mut Vec<String>) {
    let num = |k: &str| s.get(k).filter(|v| v.is_number()).map(Value::to_string);
    let exclusive = |k: &str| s.get(k) == Some(&Value::Bool(true));
    // OpenAPI 3.0 uses boolean exclusiveMinimum/Maximum, 3.1 uses numbers.
    match (num("minimum"), num("exclusiveMinimum")) {
        (_, Some(v)) => c.push(format!("Assert\\GreaterThan({v})")),
        (Some(v), _) if exclusive("exclusiveMinimum") => {
            c.push(format!("Assert\\GreaterThan({v})"))
        }
        (Some(v), _) => c.push(format!("Assert\\GreaterThanOrEqual({v})")),
        _ => {}
    }
    match (num("maximum"), num("exclusiveMaximum")) {
        (_, Some(v)) => c.push(format!("Assert\\LessThan({v})")),
        (Some(v), _) if exclusive("exclusiveMaximum") => c.push(format!("Assert\\LessThan({v})")),
        (Some(v), _) => c.push(format!("Assert\\LessThanOrEqual({v})")),
        _ => {}
    }
    if let Some(v) = num("multipleOf") {
        c.push(format!("Assert\\DivisibleBy({v})"));
    }
}

fn push_args(c: &mut Vec<String>, constraint: &str, args: &[(&str, Option<&Value>)]) {
    let parts: Vec<String> = args
        .iter()
        .filter_map(|(k, v)| v.and_then(Value::as_u64).map(|v| format!("{k}: {v}")))
        .collect();
    if !parts.is_empty() {
        c.push(format!("Assert\\{constraint}({})", parts.join(", ")));
    }
}

fn is_json(content_type: &str) -> bool {
    let ct = content_type.split(';').next().unwrap_or("").trim();
    ct == "application/json" || ct.ends_with("+json")
}

fn media_type(content_type: &str) -> &str {
    content_type.split(';').next().unwrap_or("").trim()
}

fn is_form(content_type: &str) -> bool {
    media_type(content_type) == "application/x-www-form-urlencoded"
}

fn is_multipart(content_type: &str) -> bool {
    media_type(content_type) == "multipart/form-data"
}

fn type_of(s: &Value) -> Option<&str> {
    match s.get("type")? {
        Value::String(t) if t != "null" => Some(t),
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).find(|t| *t != "null"),
        _ => None,
    }
}

fn is_null_schema(s: &Value) -> bool {
    s.get("type").and_then(Value::as_str) == Some("null")
}

fn is_nullable(s: &Value) -> bool {
    s.get("nullable") == Some(&Value::Bool(true))
        || s.get("type")
            .and_then(Value::as_array)
            .is_some_and(|ts| ts.iter().any(|t| t == "null"))
        || s.get("enum")
            .and_then(Value::as_array)
            .is_some_and(|vs| vs.contains(&Value::Null))
}

fn is_object_like(s: &Value) -> bool {
    s.get("properties").is_some()
        || s.get("allOf")
            .and_then(Value::as_array)
            .is_some_and(|a| a.len() > 1)
}

fn enum_values(s: &Value) -> Vec<&Value> {
    s.get("enum")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|v| !v.is_null())
        .collect()
}

/// String or int enum value as PHP literal.
fn php_literal(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), php_str)
}

fn enum_backing(s: &Value) -> Option<&'static str> {
    let values = enum_values(s);
    if values.is_empty() {
        None
    } else if values.iter().all(|v| v.is_string()) {
        Some("string")
    } else if values.iter().all(|v| v.is_i64()) {
        Some("int")
    } else {
        None // floats and mixed types: plain type with Assert\Choice, see schema_ty
    }
}

fn doc_lines(text: Option<&str>) -> Vec<String> {
    text.map(|t| {
        t.trim()
            .lines()
            .map(|l| l.trim_end().replace("*/", "*\\/"))
            .collect()
    })
    .unwrap_or_default()
}

fn ident(s: &str, prefix: &str) -> String {
    if s.is_empty() || s.starts_with(|c: char| c.is_ascii_digit()) {
        format!("{prefix}{s}")
    } else {
        s.into()
    }
}

/// PHP class/method names are case-insensitive, so uniqueness is checked case-insensitively.
pub fn unique(base: &str, used: &mut HashSet<String>) -> String {
    let mut name = base.to_string();
    let mut i = 2;
    while !used.insert(name.to_lowercase()) {
        name = format!("{base}{i}");
        i += 1;
    }
    name
}
