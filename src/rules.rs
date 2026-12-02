//! Translating Laravel PHP validation rules into a Laravel for Rust input field.

use crate::naming::{ident, rust_string};
use crate::probe::Probe;

#[derive(Debug, Clone, Default)]
pub struct Field {
    pub rust_name: String,
    pub ty: String,
    pub attrs: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Integer,
    Number,
    Boolean,
    List,
}

/// The field for `name` and its PHP `rules`. `column` is the model column's Rust type and whether it
/// is nullable when the input fills a model, so the field can fill it.
pub fn field(name: &str, rules: &[String], probe: &Probe, column: Option<(&str, bool)>) -> Field {
    let column_type = column.map(|(ty, _)| ty);
    let has = |rule: &str| {
        rules
            .iter()
            .any(|r| r == rule || r.starts_with(&format!("{rule}:")))
    };
    let kind = if has("integer") {
        Kind::Integer
    } else if has("numeric") || has("decimal") {
        Kind::Number
    } else if has("boolean") || has("accepted") || has("declined") {
        Kind::Boolean
    } else if has("array") || has("list") {
        Kind::List
    } else if column_type.is_some_and(|t| t.starts_with('i') || t.starts_with('u'))
        && !has("string")
    {
        Kind::Integer
    } else {
        Kind::Text
    };
    let base = match (column_type, kind) {
        (Some(ty), _) => ty.to_owned(),
        (None, Kind::Integer) => "i64".to_owned(),
        (None, Kind::Number) => "f64".to_owned(),
        (None, Kind::Boolean) => "bool".to_owned(),
        (None, Kind::List) => "Vec<serde_json::Value>".to_owned(),
        (None, Kind::Text) => "String".to_owned(),
    };
    let nullable = has("nullable");
    let required = has("required");
    let sometimes = has("sometimes");
    let ty = match column {
        Some((_, column_nullable)) => {
            let inner = if nullable && column_nullable {
                format!("Option<{base}>")
            } else {
                base.clone()
            };
            if required && !sometimes {
                inner
            } else if !column_nullable || sometimes {
                format!("Sometimes<{inner}>")
            } else {
                format!("Option<{base}>")
            }
        }
        None => match (sometimes, nullable || !required) {
            (true, true) => format!("Sometimes<Option<{base}>>"),
            (true, false) => format!("Sometimes<{base}>"),
            (false, true) => format!("Option<{base}>"),
            (false, false) => base.clone(),
        },
    };

    let mut out = Field {
        rust_name: ident(name),
        ty,
        ..Default::default()
    };
    for rule in rules {
        let (rule_name, params) = match rule.split_once(':') {
            Some((n, p)) => (n, split_params(p)),
            None => (rule.as_str(), Vec::new()),
        };
        let p = |i: usize| params.get(i).cloned().unwrap_or_default();
        let quoted = |items: &[String]| {
            items
                .iter()
                .map(|v| rust_string(v))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let attr: Option<String> = match rule_name {
            "nullable" | "sometimes" | "string" | "integer" | "numeric" | "boolean" | "array"
            | "list" => None,
            "required" | "bail" | "email" | "url" | "uuid" | "ulid" | "alpha" | "alpha_num"
            | "alpha_dash" | "ascii" | "lowercase" | "uppercase" | "confirmed" | "json" | "ip"
            | "ipv4" | "ipv6" | "mac_address" | "hex_color" | "timezone" | "accepted"
            | "declined" | "filled" | "present" | "prohibited" | "missing" | "date" | "file"
            | "image" | "after_today" | "before_today" => Some(rule_name.to_owned()),
            "max" | "min" => {
                let bound = if rule_name == "max" { "max" } else { "min" };
                Some(match kind {
                    Kind::Integer | Kind::Number => format!("{bound}_value({})", p(0)),
                    Kind::List => format!("{bound}_items({})", p(0)),
                    _ if has("file") || has("image") || has("mimes") => {
                        format!("{bound}_kilobytes({})", p(0))
                    }
                    _ => format!("{bound}_length({})", p(0)),
                })
            }
            "between" => Some(match kind {
                Kind::Integer | Kind::Number => {
                    format!("between({}, {})", float(&p(0)), float(&p(1)))
                }
                _ => format!("min_length({}), max_length({})", p(0), p(1)),
            }),
            "size" => Some(match kind {
                Kind::Integer | Kind::Number => format!("min_value({0}), max_value({0})", p(0)),
                Kind::List => format!("min_items({0}), max_items({0})", p(0)),
                _ => format!("min_length({0}), max_length({0})", p(0)),
            }),
            "in" => Some(format!("one_of({})", quoted(&params))),
            "not_in" => Some(format!("not_one_of({})", quoted(&params))),
            "enum" => {
                out.notes.push(format!(
                    "`{name}` used Rule::enum({}); consider a #[derive(Enum)] type",
                    p(0)
                ));
                Some(format!(
                    "one_of({})",
                    quoted(&split_params(&params[1..].join(",")))
                ))
            }
            "same" | "different" | "gt" | "gte" | "lt" | "lte" | "after" | "after_or_equal"
            | "before" | "before_or_equal" | "date_equals" => {
                let other = p(0);
                match other.as_str() {
                    "today" if rule_name == "after" => Some("after_today".into()),
                    "today" if rule_name == "before" => Some("before_today".into()),
                    "today" if rule_name == "after_or_equal" => Some("today_or_after".into()),
                    "today" if rule_name == "before_or_equal" => Some("today_or_before".into()),
                    _ if other.chars().all(|c| c.is_alphanumeric() || c == '_')
                        && !other.chars().next().is_some_and(|c| c.is_ascii_digit()) =>
                    {
                        Some(format!("{rule_name}({})", ident(&other)))
                    }
                    _ => {
                        out.notes.push(format!(
                            "`{name}`: `{rule}` compares with a literal; port by hand"
                        ));
                        None
                    }
                }
            }
            "digits" | "min_digits" | "max_digits" | "multiple_of" => {
                Some(format!("{rule_name}({})", p(0)))
            }
            "digits_between" => Some(format!("digits_between({}, {})", p(0), p(1))),
            "decimal" => Some(format!("decimal({})", params.join(", "))),
            "starts_with" | "ends_with" | "doesnt_start_with" | "doesnt_end_with" | "mimes"
            | "extensions" => Some(format!("{rule_name}({})", quoted(&params))),
            "mimetypes" => Some(format!("mimes({})", quoted(&params))),
            "date_format" => {
                out.notes.push(format!(
                    "`{name}`: check that date_format `{}` uses strftime syntax",
                    p(0)
                ));
                Some(format!(
                    "date_format({})",
                    rust_string(&php_date_format(&p(0)))
                ))
            }
            "regex" | "not_regex" => Some(format!(
                "{rule_name}(r#\"{}\"#)",
                php_regex(&rule[rule_name.len() + 1..])
            )),
            "unique" | "exists" => Some(database_rule(rule_name, &params, name, probe)),
            "password" => {
                out.notes.push(format!(
                    "`{name}` used a Password rule ({}); use PasswordRule in a rules() function",
                    &rule[9..]
                ));
                None
            }
            _ => {
                out.notes
                    .push(format!("`{name}`: no translation for rule `{rule}`"));
                None
            }
        };
        if let Some(attr) = attr {
            out.attrs.push(attr);
        }
    }
    out
}

fn database_rule(rule: &str, params: &[String], field: &str, probe: &Probe) -> String {
    let table = params.first().cloned().unwrap_or_default();
    let table = table.rsplit('.').next().unwrap_or_default().to_owned();
    let column = params
        .get(1)
        .filter(|c| *c != "NULL")
        .cloned()
        .unwrap_or_else(|| field.to_owned());
    match probe
        .model_for_table(&table)
        .or_else(|| probe.model(&table))
    {
        Some(model) => format!("{rule}({}::{})", model.short, ident(&column)),
        None => format!("{rule}({}, {})", rust_string(&table), rust_string(&column)),
    }
}

fn split_params(params: &str) -> Vec<String> {
    params
        .split(',')
        .map(|p| p.trim().trim_matches('"').to_owned())
        .collect()
}

fn float(value: &str) -> String {
    if value.contains('.') {
        value.to_owned()
    } else {
        format!("{value}.0")
    }
}

/// A PHP regex such as `/^[a-z]+$/i` as a Rust one such as `(?i)^[a-z]+$`.
fn php_regex(pattern: &str) -> String {
    let mut chars = pattern.chars();
    let Some(delimiter) = chars.next() else {
        return String::new();
    };
    let closing = match delimiter {
        '(' => ')',
        '{' => '}',
        '[' => ']',
        other => other,
    };
    let Some(end) = pattern.rfind(closing).filter(|&end| end > 0) else {
        return pattern.to_owned();
    };
    let body = &pattern[delimiter.len_utf8()..end];
    let flags: String = pattern[end + 1..]
        .chars()
        .filter(|c| "imsx".contains(*c))
        .collect();
    if flags.is_empty() {
        body.to_owned()
    } else {
        format!("(?{flags}){body}")
    }
}

fn php_date_format(format: &str) -> String {
    format
        .chars()
        .map(|c| match c {
            'Y' => "%Y".to_owned(),
            'y' => "%y".to_owned(),
            'm' => "%m".to_owned(),
            'd' => "%d".to_owned(),
            'H' => "%H".to_owned(),
            'i' => "%M".to_owned(),
            's' => "%S".to_owned(),
            other => other.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(list: &[&str]) -> Vec<String> {
        list.iter().map(|r| r.to_string()).collect()
    }

    #[test]
    fn translates_common_rules() {
        let probe = Probe::default();
        let f = field(
            "title",
            &rules(&["required", "string", "max:120"]),
            &probe,
            None,
        );
        assert_eq!(f.ty, "String");
        assert_eq!(f.attrs, vec!["required", "max_length(120)"]);

        let f = field(
            "status",
            &rules(&["sometimes", "in:\"draft\",\"published\""]),
            &probe,
            None,
        );
        assert_eq!(f.ty, "Sometimes<Option<String>>");
        assert_eq!(f.attrs, vec!["one_of(\"draft\", \"published\")"]);

        let f = field(
            "category_id",
            &rules(&["nullable", "integer", "exists:categories,id"]),
            &probe,
            None,
        );
        assert_eq!(f.ty, "Option<i64>");
        assert_eq!(f.attrs, vec!["exists(\"categories\", \"id\")"]);

        let f = field(
            "age",
            &rules(&["required", "integer", "min:18"]),
            &probe,
            None,
        );
        assert_eq!(f.attrs, vec!["required", "min_value(18)"]);

        let f = field("code", &rules(&["regex:/^[A-Z]{3}$/i"]), &probe, None);
        assert_eq!(f.attrs, vec!["regex(r#\"(?i)^[A-Z]{3}$\"#)"]);
    }
}
