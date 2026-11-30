//! A destructive metadata change between two refs. It names the schema element —
//! the type and attribute ids — and counts, never a code value.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub rule: &'static str,
    #[serde(rename = "type")]
    pub type_id: String,
    pub attribute: String,
    pub message: String,
}
