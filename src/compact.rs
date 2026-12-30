//! Trims match results before they reach the client.
//!
//! pcli2's match JSON repeats each asset's timestamps, tenant, folder and full
//! metadata, plus a long comparison URL, on every row. That buries the paths and
//! scores a model needs and can exceed a client's result limit. The compact form
//! keeps the same structure and key names with fewer fields, so code that reads
//! `matches[0].asset.path` works on both.

use serde_json::{Map, Value};

/// The keys under which match output nests an asset.
const ASSET_KEYS: [&str; 4] = [
    "asset",
    "referenceAsset",
    "reference_asset",
    "candidateAsset",
];
const DROPPED_ROW_KEYS: [&str; 2] = ["comparisonUrl", "transformation"];

/// What the caller asked for, read from a match tool's arguments.
#[derive(Debug, PartialEq)]
pub struct Options {
    full: bool,
    metadata: bool,
    pretty: bool,
    limit: Option<usize>,
}

impl Options {
    /// Reads the options. `detail` and `limit` shape JSON on the server, so asking
    /// for either with another format is refused rather than ignored.
    /// `server_limit` is false for tools whose `limit` pcli2 itself applies.
    pub fn from_args(args: &Value, server_limit: bool) -> Result<Self, String> {
        let format = args.get("format").and_then(Value::as_str).unwrap_or("json");
        let limit = args
            .get("limit")
            .filter(|value| server_limit && !value.is_null())
            .map(|value| crate::tools::parse_u64("limit", value))
            .transpose()?;
        if limit == Some(0) {
            return Err("Invalid argument 'limit': must be at least 1".to_string());
        }
        let detail = args.get("detail").and_then(Value::as_str);
        if format != "json" {
            for (key, given) in [("detail", detail.is_some()), ("limit", limit.is_some())] {
                if given {
                    return Err(format!(
                        "Invalid argument '{key}': it applies to JSON output only, not format={format}"
                    ));
                }
            }
        }
        let flag = |key| {
            args.get(key)
                .is_some_and(|v| crate::tools::parse_bool(key, v).unwrap_or(false))
        };
        Ok(Self {
            full: detail == Some("full"),
            metadata: flag("metadata"),
            pretty: flag("pretty"),
            limit: limit.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
        })
    }

    /// Applies the options to pcli2's output. Returns the new text and, when rows
    /// were left out, a note saying so. Output that is not JSON is unchanged.
    pub fn apply(&self, text: String) -> (String, Option<String>) {
        if self.full && self.limit.is_none() {
            return (text, None);
        }
        let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
            return (text, None);
        };
        let note = self.limit.and_then(|limit| keep_best(&mut value, limit));
        if !self.full {
            self.trim(&mut value);
        }
        let rendered = if self.pretty {
            serde_json::to_string_pretty(&value)
        } else {
            serde_json::to_string(&value)
        };
        (rendered.unwrap_or(text), note)
    }

    fn trim(&self, value: &mut Value) {
        if let Value::Object(report) = value {
            self.trim_assets(report);
        }
        for row in rows_mut(value).into_iter().flatten() {
            if let Value::Object(row) = row {
                row.retain(|key, _| !DROPPED_ROW_KEYS.contains(&key.as_str()));
                self.trim_assets(row);
            }
        }
    }

    fn trim_assets(&self, parent: &mut Map<String, Value>) {
        for key in ASSET_KEYS {
            if let Some(Value::Object(asset)) = parent.get_mut(key) {
                asset.retain(|key, value| match key.as_str() {
                    "id" | "uuid" | "path" => true,
                    // Only the exceptions are worth a reader's attention.
                    "isAssembly" => value == &Value::Bool(true),
                    "state" => value != "finished",
                    "metadata" => self.metadata,
                    _ => false,
                });
            }
        }
    }
}

/// The match rows: the document itself, or its `matches`.
fn rows_mut(value: &mut Value) -> Option<&mut Vec<Value>> {
    match value {
        Value::Array(rows) => Some(rows),
        Value::Object(report) => report.get_mut("matches")?.as_array_mut(),
        _ => None,
    }
}

/// Keeps the `limit` highest-scoring rows, best first, and describes the cut.
fn keep_best(value: &mut Value, limit: usize) -> Option<String> {
    let rows = rows_mut(value)?;
    let total = rows.len();
    if total <= limit {
        return None;
    }
    rows.sort_by(|a, b| score(b).total_cmp(&score(a)));
    rows.truncate(limit);
    Some(format!(
        "Showing the {limit} highest-scoring of {total} matches; {} were left out by `limit`",
        total - limit
    ))
}

/// A row's score. A part match has one per direction; the better one counts,
/// since a small part inside a large assembly scores low the other way.
fn score(row: &Value) -> f64 {
    [
        "matchPercentage",
        "forwardMatchPercentage",
        "reverseMatchPercentage",
    ]
    .iter()
    .filter_map(|key| row.get(key)?.as_f64())
    .fold(f64::NEG_INFINITY, f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn options(args: Value) -> Options {
        Options::from_args(&args, true).unwrap()
    }

    fn asset(path: &str) -> Value {
        json!({"id": path, "tenantId": "t", "path": path, "folderId": "f", "type": "model",
               "createdAt": "x", "updatedAt": "x", "state": "finished", "isAssembly": false,
               "metadata": {"color": "blue"}})
    }

    fn apply(args: Value, output: &Value) -> (Value, Option<String>) {
        let (text, note) = options(args).apply(output.to_string());
        (serde_json::from_str(&text).unwrap(), note)
    }

    #[test]
    fn folder_rows_keep_structure_and_lose_bulk() {
        let output = json!([{"referenceAsset": asset("/a"), "candidateAsset": asset("/b"),
            "matchPercentage": 89.5, "transformation": null, "comparisonUrl": "u",
            "groupId": 1, "groupSize": 2}]);
        let (value, note) = apply(json!({}), &output);
        assert_eq!(
            value,
            json!([{"referenceAsset": {"id": "/a", "path": "/a"},
                "candidateAsset": {"id": "/b", "path": "/b"},
                "matchPercentage": 89.5, "groupId": 1, "groupSize": 2}])
        );
        assert!(note.is_none());
    }

    #[test]
    fn asset_report_keeps_exceptions_and_requested_metadata() {
        let mut odd = asset("/b");
        odd["isAssembly"] = json!(true);
        odd["state"] = json!("failed");
        let output = json!({"reference_asset": asset("/a"), "matches": [{"asset": odd}]});
        let (value, _) = apply(json!({"metadata": true}), &output);
        assert_eq!(value["reference_asset"]["metadata"]["color"], "blue");
        assert_eq!(
            value["matches"][0]["asset"],
            json!({"id": "/b", "path": "/b", "isAssembly": true, "state": "failed",
                   "metadata": {"color": "blue"}})
        );
    }

    #[test]
    fn full_detail_and_other_text_are_untouched() {
        let text = "[ {\"comparisonUrl\": \"u\"} ]".to_string();
        assert_eq!(
            options(json!({"detail": "full"})).apply(text.clone()),
            (text, None)
        );
        assert_eq!(
            options(json!({})).apply("A,B\n1,2".into()).0,
            "A,B\n1,2".to_string()
        );
    }

    #[test]
    fn limit_keeps_the_best_and_says_so() {
        let output = json!([
            {"forwardMatchPercentage": 50.0, "reverseMatchPercentage": 10.0},
            {"forwardMatchPercentage": 5.0, "reverseMatchPercentage": 99.0},
            {"forwardMatchPercentage": 60.0, "reverseMatchPercentage": 20.0}
        ]);
        let (value, note) = apply(json!({"limit": 2}), &output);
        assert_eq!(value[0]["reverseMatchPercentage"], 99.0);
        assert_eq!(value[1]["forwardMatchPercentage"], 60.0);
        assert!(note.unwrap().contains("2 highest-scoring of 3 matches"));
        assert!(apply(json!({"limit": 3}), &output).1.is_none());
    }

    #[test]
    fn json_only_options_are_refused_for_other_formats() {
        for args in [
            json!({"format": "csv", "detail": "compact"}),
            json!({"format": "csv", "limit": 5}),
            json!({"limit": 0}),
        ] {
            assert!(Options::from_args(&args, true).is_err(), "{args}");
        }
        // pcli2 applies its own `limit` to every format.
        assert!(Options::from_args(&json!({"format": "csv", "limit": 5}), false).is_ok());
    }
}
