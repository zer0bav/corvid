use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};

/// Opaque pagination cursor: base64 of `{"id":"<id>","order_value":<v|null>}`
/// (the same shape as the upstream API, so clients can round-trip it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub id: String,
    pub order_value: Option<serde_json::Value>,
}

impl Cursor {
    pub fn from_id(id: i64) -> Self {
        Cursor {
            id: id.to_string(),
            order_value: None,
        }
    }

    pub fn encode(&self) -> String {
        STANDARD.encode(serde_json::to_vec(self).expect("cursor serializes"))
    }

    pub fn decode(s: &str) -> crate::Result<Self> {
        let bytes = STANDARD.decode(s).map_err(|_| crate::Error::Cursor)?;
        serde_json::from_slice(&bytes).map_err(|_| crate::Error::Cursor)
    }

    pub fn id(&self) -> crate::Result<i64> {
        self.id.parse().map_err(|_| crate::Error::Cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_upstream_shape() {
        assert_eq!(
            Cursor::from_id(5).encode(),
            "eyJpZCI6IjUiLCJvcmRlcl92YWx1ZSI6bnVsbH0="
        );
        assert_eq!(
            Cursor::decode("eyJpZCI6IjUxMzkiLCJvcmRlcl92YWx1ZSI6bnVsbH0=")
                .unwrap()
                .id()
                .unwrap(),
            5139
        );
    }
}
