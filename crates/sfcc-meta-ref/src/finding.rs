//! What `check` reports. A finding carries a type id, an attribute id and a
//! position — never an attribute's value — so nothing sensitive leaks.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub rule: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}
