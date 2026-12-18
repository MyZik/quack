use crate::config::Config;

/// Class prefixes for models and enums as seen from the file being rendered.
#[derive(Clone, Copy)]
pub struct Px {
    pub model: &'static str,
    pub enumeration: &'static str,
}

/// Inside model files: models share the namespace, enums are imported with `use`.
pub const IN_MODEL: Px = Px {
    model: "",
    enumeration: "",
};
/// Inside the client, which imports the `Model` and `Enum` namespaces.
pub const IN_CLIENT: Px = Px {
    model: "Model\\",
    enumeration: "Enum\\",
};

/// PHP-side type of a schema.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Str,
    Int,
    Float,
    Bool,
    Mixed,
    DateTime,
    Date,
    /// `format: binary`; a stream becomes a file part in multipart bodies.
    Binary,
    Model(String),
    Enum(String),
    List(Box<Ty>),
    Map(Box<Ty>),
    /// `oneOf`/`anyOf` of scalar types.
    Union(Vec<Ty>),
    /// `oneOf`/`anyOf` of models picked by a discriminator property: (value, class) pairs.
    OneOf {
        prop: String,
        cases: Vec<(String, String)>,
    },
}

impl Ty {
    pub fn decl(&self, p: Px) -> String {
        match self {
            Ty::Str => "string".into(),
            Ty::Int => "int".into(),
            Ty::Float => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Mixed => "mixed".into(),
            Ty::DateTime | Ty::Date => "\\DateTimeImmutable".into(),
            Ty::Model(c) => format!("{}{c}", p.model),
            Ty::Enum(c) => format!("{}{c}", p.enumeration),
            Ty::List(_) | Ty::Map(_) => "array".into(),
            Ty::Binary => "\\Psr\\Http\\Message\\StreamInterface|string".into(),
            Ty::Union(ts) => ts.iter().map(|t| t.decl(p)).collect::<Vec<_>>().join("|"),
            Ty::OneOf { cases, .. } => {
                let mut classes: Vec<String> = vec![];
                for (_, c) in cases {
                    let c = format!("{}{c}", p.model);
                    if !classes.contains(&c) {
                        classes.push(c);
                    }
                }
                classes.join("|")
            }
        }
    }

    pub fn nullable_decl(&self, p: Px) -> String {
        match self {
            Ty::Mixed => "mixed".into(),
            Ty::Binary | Ty::Union(_) | Ty::OneOf { .. } => format!("{}|null", self.decl(p)),
            _ => format!("?{}", self.decl(p)),
        }
    }

    pub fn doc(&self, p: Px) -> String {
        match self {
            Ty::List(t) => format!("list<{}>", t.doc(p)),
            Ty::Map(t) => format!("array<string, {}>", t.doc(p)),
            _ => self.decl(p),
        }
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Ty::List(_) | Ty::Map(_))
    }

    /// Enum classes used by this type, for `use` statements.
    pub fn enums(&self) -> Vec<&str> {
        match self {
            Ty::Enum(c) => vec![c],
            Ty::List(t) | Ty::Map(t) => t.enums(),
            _ => vec![],
        }
    }

    pub fn has_model(&self) -> bool {
        match self {
            Ty::Model(_) | Ty::OneOf { .. } => true,
            Ty::List(t) | Ty::Map(t) => t.has_model(),
            _ => false,
        }
    }

    /// JSON-decoded value can be used as-is.
    pub fn identity(&self) -> bool {
        match self {
            Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Mixed | Ty::Binary | Ty::Union(_) => {
                true
            }
            Ty::List(t) | Ty::Map(t) => t.identity(),
            _ => false,
        }
    }

    /// PHP expression turning the JSON-decoded value `e` into this type.
    pub fn decode(&self, e: &str, p: Px) -> String {
        if self.identity() {
            return e.into();
        }
        match self {
            Ty::DateTime | Ty::Date => format!("new \\DateTimeImmutable({e})"),
            Ty::Model(c) => format!("{}{c}::fromArray({e})", p.model),
            Ty::Enum(c) => format!("{}{c}::from({e})", p.enumeration),
            Ty::OneOf { prop, cases } => {
                let arms: Vec<String> = cases
                    .iter()
                    .map(|(v, c)| format!("{} => {}{c}::fromArray($d)", php_str(v), p.model))
                    .collect();
                let msg = php_str(&format!("Unknown \"{prop}\" discriminator value."));
                format!(
                    "(static fn (array $d): {} => match ($d[{}] ?? null) {{ {}, default => throw new \\UnexpectedValueException({msg}) }})({e})",
                    self.decl(p),
                    php_str(prop),
                    arms.join(", ")
                )
            }
            // First-class callables where the item decoder is a plain static call (mago prefers them).
            Ty::List(t) | Ty::Map(t) if matches!(**t, Ty::Model(_) | Ty::Enum(_)) => {
                let method = if matches!(**t, Ty::Model(_)) {
                    "fromArray"
                } else {
                    "from"
                };
                format!("array_map({}::{method}(...), {e})", t.decl(p))
            }
            Ty::List(t) | Ty::Map(t) => {
                format!(
                    "array_map(static fn (mixed $v): {} => {}, {e})",
                    t.decl(p),
                    t.decode("$v", p)
                )
            }
            _ => unreachable!("identity types return early"),
        }
    }

    /// PHP expression turning `e` (of this type, maybe null) into a JSON-encodable value.
    pub fn encode(&self, e: &str, nullable: bool, p: Px, cfg: &Config) -> String {
        if self.identity() && !matches!(self, Ty::Map(_)) {
            return e.into();
        }
        let arrow = if nullable { "?->" } else { "->" };
        match self {
            Ty::DateTime => format!("{e}{arrow}format({})", php_str(&cfg.date_format)),
            Ty::Date => format!("{e}{arrow}format({})", php_str(&cfg.full_date_format)),
            Ty::Model(_) | Ty::OneOf { .. } => format!("{e}{arrow}toArray()"),
            Ty::Enum(_) => format!("{e}{arrow}value"),
            Ty::List(t) | Ty::Map(t) => {
                let mut map = if t.identity() {
                    e.to_string()
                } else {
                    format!(
                        "array_map(static fn ({} $v): mixed => {}, {e})",
                        t.decl(p),
                        t.encode("$v", false, p, cfg)
                    )
                };
                // An empty PHP array encodes as JSON [], but a map must be {}.
                if matches!(self, Ty::Map(_)) {
                    map = format!("([] === {e} ? new \\stdClass() : {map})");
                }
                if nullable {
                    format!("null === {e} ? null : {map}")
                } else {
                    map
                }
            }
            _ => unreachable!("identity types return early"),
        }
    }
}

/// Single-quoted PHP string literal.
pub fn php_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// OpenAPI (ECMA) pattern as PCRE with `/` delimiters.
pub fn regex_literal(pattern: &str) -> String {
    let mut out = String::from("/");
    let mut escaped = false;
    for c in pattern.chars() {
        if c == '/' && !escaped {
            out.push('\\');
        }
        escaped = c == '\\' && !escaped;
        out.push(c);
    }
    out.push_str("/u");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_php_strings_and_regex_delimiters() {
        assert_eq!(php_str(r"it's \d"), r"'it\'s \\d'");
        assert_eq!(regex_literal(r"^a/b\/c\\/d$"), r"/^a\/b\/c\\\/d$/u");
    }
}
