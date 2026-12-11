use crate::config::Config;

/// PHP-side type of a schema. `p` arguments are the class prefix (e.g. `Model\`) for the calling file.
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Str,
    Int,
    Float,
    Bool,
    Mixed,
    DateTime,
    Date,
    Model(String),
    Enum(String),
    List(Box<Ty>),
    Map(Box<Ty>),
}

impl Ty {
    pub fn decl(&self, p: &str) -> String {
        match self {
            Ty::Str => "string".into(),
            Ty::Int => "int".into(),
            Ty::Float => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Mixed => "mixed".into(),
            Ty::DateTime | Ty::Date => "\\DateTimeImmutable".into(),
            Ty::Model(c) | Ty::Enum(c) => format!("{p}{c}"),
            Ty::List(_) | Ty::Map(_) => "array".into(),
        }
    }

    pub fn nullable_decl(&self, p: &str) -> String {
        match self {
            Ty::Mixed => "mixed".into(),
            _ => format!("?{}", self.decl(p)),
        }
    }

    pub fn doc(&self, p: &str) -> String {
        match self {
            Ty::List(t) => format!("list<{}>", t.doc(p)),
            Ty::Map(t) => format!("array<string, {}>", t.doc(p)),
            _ => self.decl(p),
        }
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Ty::List(_) | Ty::Map(_))
    }

    pub fn has_model(&self) -> bool {
        match self {
            Ty::Model(_) => true,
            Ty::List(t) | Ty::Map(t) => t.has_model(),
            _ => false,
        }
    }

    /// JSON-decoded value can be used as-is.
    pub fn identity(&self) -> bool {
        match self {
            Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Mixed => true,
            Ty::List(t) | Ty::Map(t) => t.identity(),
            _ => false,
        }
    }

    /// PHP expression turning the JSON-decoded value `e` into this type.
    pub fn decode(&self, e: &str, p: &str) -> String {
        if self.identity() {
            return e.into();
        }
        match self {
            Ty::DateTime | Ty::Date => format!("new \\DateTimeImmutable({e})"),
            Ty::Model(c) => format!("{p}{c}::fromArray({e})"),
            Ty::Enum(c) => format!("{p}{c}::from({e})"),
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
    pub fn encode(&self, e: &str, nullable: bool, p: &str, cfg: &Config) -> String {
        if self.identity() {
            return e.into();
        }
        let arrow = if nullable { "?->" } else { "->" };
        match self {
            Ty::DateTime => format!("{e}{arrow}format({})", php_str(&cfg.date_format)),
            Ty::Date => format!("{e}{arrow}format({})", php_str(&cfg.full_date_format)),
            Ty::Model(_) => format!("{e}{arrow}toArray()"),
            Ty::Enum(_) => format!("{e}{arrow}value"),
            Ty::List(t) | Ty::Map(t) => {
                // shortcut: an empty map encodes as JSON [] instead of {}; wrap in (object) if an API rejects that
                let map = format!(
                    "array_map(static fn ({} $v): mixed => {}, {e})",
                    t.decl(p),
                    t.encode("$v", false, p, cfg)
                );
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
