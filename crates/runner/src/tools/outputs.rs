//! Results that a turn returns as data, and a check whether they have the form that was asked
//! for.

use std::collections::HashMap;
use std::sync::Mutex;

use dar_agent_protocol::head;
use serde_json::Value;

/// How many are kept.
const MOST: usize = 200;
const DEEPEST: usize = 40;

/// By the message that asked for them, which is also the name of the turn.
#[derive(Default)]
pub struct Outputs(Mutex<HashMap<String, Output>>);

struct Output {
    age: usize,
    schema: Value,
    value: Option<Value>,
}

impl Outputs {
    /// Keeps the form, and answers what the agent is told about it.
    pub fn want(&self, message_id: &str, schema: Value) -> String {
        let said = format!(
            "\n\nReturn the result of this turn as data: call the tool `submit_output` with JSON \
             that matches this schema.\n\n```json\n{schema}\n```"
        );
        let mut all = self.0.lock().expect("outputs");
        let newest = all.values().map(|o| o.age).max().unwrap_or(0);
        if all.len() >= MOST {
            let oldest = all.iter().min_by_key(|(_, o)| o.age);
            if let Some(oldest) = oldest.map(|(id, _)| id.clone()) {
                all.remove(&oldest);
            }
        }
        all.entry(message_id.to_owned()).or_insert(Output {
            age: newest + 1,
            schema,
            value: None,
        });
        said
    }

    pub fn wanted(&self, message_id: &str) -> bool {
        self.0.lock().expect("outputs").contains_key(message_id)
    }

    pub fn get(&self, message_id: &str) -> Option<Value> {
        let all = self.0.lock().expect("outputs");
        all.get(message_id).and_then(|o| o.value.clone())
    }

    /// Takes the result of a turn, or answers what is wrong with it.
    pub fn submit(&self, message_id: &str, json: &str) -> Result<(), String> {
        let value: Value =
            serde_json::from_str(json).map_err(|e| format!("This is not JSON: {e}"))?;
        let mut all = self.0.lock().expect("outputs");
        let Some(output) = all.get_mut(message_id) else {
            return Err("Nobody asked for the result of this turn as data.".into());
        };
        check(&output.schema, &value, "the result", 0)?;
        output.value = Some(value);
        Ok(())
    }
}

/// The parts of JSON Schema that agents use. What is not known here is not checked.
fn check(schema: &Value, value: &Value, at: &str, depth: usize) -> Result<(), String> {
    let wrong = |what: String| Err(format!("{at} {what}"));
    if schema == &Value::Bool(false) {
        return wrong("is not allowed".into());
    }
    if depth > DEEPEST {
        return Ok(());
    }
    let is = |kind: &str| match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    };
    let kinds: Vec<&str> = match &schema["type"] {
        Value::String(kind) => vec![kind],
        Value::Array(kinds) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !kinds.is_empty() && !kinds.iter().any(|kind| is(kind)) {
        return wrong(format!("must be {}", kinds.join(" or ")));
    }
    if let Some(allowed) = schema["enum"].as_array()
        && !allowed.contains(value)
    {
        let allowed: Vec<String> = allowed.iter().map(Value::to_string).collect();
        return wrong(format!("must be one of {}", head(&allowed.join(", "), 500)));
    }
    if let Some(only) = schema.get("const")
        && only != value
    {
        return wrong(format!("must be {only}"));
    }
    let limit = |name: &str| schema[name].as_f64();
    let sizes = [
        (value.as_f64(), "minimum", "maximum", ""),
        (
            value.as_str().map(|s| s.chars().count() as f64),
            "minLength",
            "maxLength",
            " characters",
        ),
        (
            value.as_array().map(|a| a.len() as f64),
            "minItems",
            "maxItems",
            " items",
        ),
    ];
    for (size, least, most, unit) in sizes {
        let Some(size) = size else { continue };
        if let Some(least) = limit(least).filter(|l| size < *l) {
            return wrong(format!("must have at least {least}{unit}"));
        }
        if let Some(most) = limit(most).filter(|m| size > *m) {
            return wrong(format!("must have at most {most}{unit}"));
        }
    }
    if let Some(items) = value.as_array()
        && let Some(schema) = schema.get("items")
    {
        for (i, item) in items.iter().enumerate() {
            check(schema, item, &format!("{at}[{i}]"), depth + 1)?;
        }
    }
    if let Some(fields) = value.as_object() {
        for name in schema["required"].as_array().into_iter().flatten() {
            let name = name.as_str().unwrap_or_default();
            if !fields.contains_key(name) {
                return wrong(format!("has no \"{name}\""));
            }
        }
        for (name, field) in fields {
            let known = schema["properties"].get(name);
            match known.or(schema.get("additionalProperties")) {
                Some(Value::Bool(false)) => {
                    return wrong(format!("may not have \"{name}\""));
                }
                Some(schema) => check(schema, field, &format!("{at}.{name}"), depth + 1)?,
                None => {}
            }
        }
    }
    for schema in schema["allOf"].as_array().into_iter().flatten() {
        check(schema, value, at, depth + 1)?;
    }
    for name in ["anyOf", "oneOf"] {
        if let Some(some) = schema[name].as_array() {
            let mut last = None;
            let fits = some.iter().any(|schema| {
                let checked = check(schema, value, at, depth + 1);
                last = checked.clone().err().or(last.take());
                checked.is_ok()
            });
            if let Some(last) = last.filter(|_| !fits) {
                return Err(last);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_must_have_the_form_that_was_asked_for() {
        let outputs = Outputs::default();
        let schema = json!({
            "type": "object", "required": ["name", "parts"], "additionalProperties": false,
            "properties": {
                "name": { "type": "string", "minLength": 2 },
                "state": { "enum": ["good", "bad"] },
                "parts": { "type": "array", "items": { "anyOf": [{ "type": "integer" }, { "type": "null" }] } },
            },
        });
        assert!(outputs.submit("a", "{}").is_err());
        assert!(outputs.want("a", schema).contains("submit_output"));
        for (json, wrong) in [
            ("nothing", "not JSON"),
            ("[]", "must be object"),
            (r#"{"name":"ab"}"#, "\"parts\""),
            (r#"{"name":"a","parts":[]}"#, "at least 2"),
            (r#"{"name":"ab","parts":[1,"x"]}"#, "the result.parts[1]"),
            (r#"{"name":"ab","parts":[],"state":"so"}"#, "one of"),
            (r#"{"name":"ab","parts":[],"other":1}"#, "\"other\""),
        ] {
            let said = outputs.submit("a", json).unwrap_err();
            assert!(said.contains(wrong), "{said}");
            assert_eq!(outputs.get("a"), None);
        }
        outputs
            .submit("a", r#"{"name":"ab","parts":[1,null]}"#)
            .unwrap();
        assert_eq!(outputs.get("a").unwrap()["name"], "ab");
        for n in 0..MOST {
            outputs.want(&n.to_string(), json!({}));
        }
        assert!(!outputs.wanted("a") && outputs.wanted("0"));
    }
}
