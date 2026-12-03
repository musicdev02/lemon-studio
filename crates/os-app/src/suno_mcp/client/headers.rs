// Copyright (C) 2026 OpenAI
// SPDX-License-Identifier: GPL-3.0-or-later
// This file is part of Lemon Studio: https://github.com/ItsAlphaNeon/Lemon-Studio

//! HTTP field mirroring for stateless MCP. Tool annotations describe exact property paths.

use std::collections::BTreeSet;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use ureq::http::HeaderName;

enum Kind {
    Text,
    Integer,
    Boolean,
}

pub(super) struct Field {
    pub name: HeaderName,
    path: Vec<String>,
    kind: Kind,
}

impl Field {
    pub fn value(&self, arguments: &Value) -> Result<Option<String>, &'static str> {
        let Some(value) = self.path.iter().try_fold(arguments, |parent, key| parent.get(key)) else {
            return Ok(None);
        };
        if value.is_null() {
            return Ok(None);
        }
        let text = match self.kind {
            Kind::Text => value.as_str().map(str::to_owned),
            Kind::Integer => value
                .as_f64()
                .filter(|number| number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0)
                .map(|number| (number as i64).to_string()),
            Kind::Boolean => value.as_bool().map(|value| value.to_string()),
        }
        .ok_or("A tool argument does not match its declared MCP header type")?;
        Ok(Some(encode(&text)))
    }
}

pub(super) fn encode(text: &str) -> String {
    let reserved = text.starts_with("=?base64?") && text.ends_with("?=");
    if !reserved
        && text.trim_matches([' ', '\t']) == text
        && text.bytes().all(|b| (b' '..=b'~').contains(&b) || b == b'\t')
    {
        return text.to_owned();
    }
    format!("=?base64?{}?=", STANDARD.encode(text))
}

pub(super) fn fields(schema: &Value) -> Result<Vec<Field>, ()> {
    let mut found = Vec::new();
    collect(schema, &mut Vec::new(), &mut BTreeSet::new(), &mut found, true)?;
    Ok(found)
}

fn collect(
    schema: &Value,
    path: &mut Vec<String>,
    names: &mut BTreeSet<String>,
    fields: &mut Vec<Field>,
    reachable: bool,
) -> Result<(), ()> {
    if let Some(annotation) = schema.get("x-mcp-header") {
        let suffix = annotation.as_str().filter(|s| !s.is_empty()).ok_or(())?;
        if !reachable || path.is_empty() || !names.insert(suffix.to_ascii_lowercase()) {
            return Err(());
        }
        let name = HeaderName::from_bytes(format!("Mcp-Param-{suffix}").as_bytes()).map_err(|_| ())?;
        let kind = match schema["type"].as_str() {
            Some("string") => Kind::Text,
            Some("integer") => Kind::Integer,
            Some("boolean") => Kind::Boolean,
            _ => return Err(()),
        };
        fields.push(Field { name, path: path.clone(), kind });
    }
    let Some(object) = schema.as_object() else { return Ok(()) };
    for (keyword, children) in object {
        match keyword.as_str() {
            "properties" | "$defs" | "definitions" | "patternProperties" | "dependentSchemas" | "dependencies" => {
                if let Some(children) = children.as_object() {
                    for (key, child) in children {
                        path.push(key.clone());
                        collect(child, path, names, fields, reachable && keyword == "properties")?;
                        path.pop();
                    }
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" | "items" if children.is_array() => {
                for child in children.as_array().unwrap() {
                    collect(child, path, names, fields, false)?;
                }
            }
            "additionalItems"
            | "additionalProperties"
            | "contains"
            | "contentSchema"
            | "else"
            | "if"
            | "items"
            | "not"
            | "propertyNames"
            | "then"
            | "unevaluatedItems"
            | "unevaluatedProperties" => {
                collect(children, path, names, fields, false)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn encodes_ambiguous_values_and_whitespace_at_boundaries() {
        assert_eq!(encode("west-1"), "west-1");
        assert_eq!(encode("a\tb"), "a\tb");
        assert_eq!(encode(" padded "), "=?base64?IHBhZGRlZCA=?=");
        assert_eq!(encode("=?base64?literal?="), "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?=");
        assert_eq!(encode("x\ny"), "=?base64?eAp5?=");
    }
}
