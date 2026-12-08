//! Custom scalars with the upstream wire formats (see `spec/compat.md`).

use async_graphql::{InputValueError, InputValueResult, Scalar, ScalarType, Value};
use base64::{engine::general_purpose::STANDARD, Engine};

/// Milliseconds since the Unix epoch.
pub struct Timestamp(pub i64);

impl Timestamp {
    /// From a stored RFC 3339 string.
    pub fn from_stored(s: &str) -> Self {
        Timestamp(chrono::DateTime::parse_from_rfc3339(s).map(|d| d.timestamp_millis()).unwrap_or(0))
    }
}

#[Scalar]
impl ScalarType for Timestamp {
    fn parse(value: Value) -> InputValueResult<Self> {
        match value {
            Value::Number(n) => n.as_i64().map(Timestamp).ok_or_else(|| InputValueError::custom("expected an integer")),
            other => Err(InputValueError::expected_type(other)),
        }
    }
    fn to_value(&self) -> Value {
        Value::Number(self.0.into())
    }
}

/// RFC 3339 date-time string.
pub struct DateTime(pub String);

#[Scalar]
impl ScalarType for DateTime {
    fn parse(value: Value) -> InputValueResult<Self> {
        match value {
            Value::String(s) => Ok(DateTime(s)),
            other => Err(InputValueError::expected_type(other)),
        }
    }
    fn to_value(&self) -> Value {
        Value::String(self.0.clone())
    }
}

/// Binary data, base64-encoded.
pub struct Blob(pub Vec<u8>);

#[Scalar]
impl ScalarType for Blob {
    fn parse(value: Value) -> InputValueResult<Self> {
        match value {
            Value::String(s) => STANDARD.decode(s).map(Blob).map_err(|_| InputValueError::custom("invalid base64")),
            other => Err(InputValueError::expected_type(other)),
        }
    }
    fn to_value(&self) -> Value {
        Value::String(STANDARD.encode(&self.0))
    }
}

/// An arbitrary JSON object (used for workflow definitions).
pub struct JsonObject(pub serde_json::Value);

#[Scalar(name = "JsonObject")]
impl ScalarType for JsonObject {
    fn parse(value: Value) -> InputValueResult<Self> {
        let json = value.into_json().map_err(|e| InputValueError::custom(e.to_string()))?;
        if json.is_object() {
            Ok(JsonObject(json))
        } else {
            Err(InputValueError::custom("expected a JSON object"))
        }
    }
    fn to_value(&self) -> Value {
        Value::from_json(self.0.clone()).unwrap_or(Value::Null)
    }
}

macro_rules! int_scalar {
    ($name:ident) => {
        pub struct $name(pub i64);

        #[Scalar]
        impl ScalarType for $name {
            fn parse(value: Value) -> InputValueResult<Self> {
                match value {
                    Value::Number(n) => n.as_i64().map($name).ok_or_else(|| InputValueError::custom("expected an integer")),
                    other => Err(InputValueError::expected_type(other)),
                }
            }
            fn to_value(&self) -> Value {
                Value::Number(self.0.into())
            }
        }
    };
}

int_scalar!(Port);
int_scalar!(Snapshot);

macro_rules! string_scalar {
    ($name:ident) => {
        pub struct $name(pub String);

        #[Scalar]
        impl ScalarType for $name {
            fn parse(value: Value) -> InputValueResult<Self> {
                match value {
                    Value::String(s) => Ok($name(s)),
                    other => Err(InputValueError::expected_type(other)),
                }
            }
            fn to_value(&self) -> Value {
                Value::String(self.0.clone())
            }
        }
    };
}

string_scalar!(Uri);
string_scalar!(Url);
string_scalar!(Token);
string_scalar!(Rank);
string_scalar!(Sensitive);
