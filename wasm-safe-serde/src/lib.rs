//! WASM-safe serialization helpers for serde
//!
//! This crate provides serialization modules that handle JavaScript's
//! Number.MAX_SAFE_INTEGER limit (2^53 - 1 = 9007199254740991) by
//! automatically converting large u64 values to strings.

/// Serializes u64 values as strings when they exceed JavaScript's safe integer limit
/// (Number.MAX_SAFE_INTEGER = 2^53 - 1 = 9007199254740991)
///
/// Use with `#[serde(with = "wasm_safe_serde::u64_option")]`
pub mod u64_option {
    use serde::{Deserialize, Deserializer, Serializer};

    const MAX_SAFE_JS_INTEGER: u64 = 9007199254740991;

    pub fn serialize<S>(value: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(val) if *val > MAX_SAFE_JS_INTEGER => serializer.serialize_str(&val.to_string()),
            Some(val) => serializer.serialize_u64(*val),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde_json::Value;
        let value = Value::deserialize(deserializer)?;

        match value {
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    Ok(Some(u))
                } else {
                    Err(serde::de::Error::custom("Invalid number for u64"))
                }
            }
            Value::String(s) => s
                .parse::<u64>()
                .map(Some)
                .map_err(|_| serde::de::Error::custom("Invalid string for u64")),
            Value::Null => Ok(None),
            _ => Err(serde::de::Error::custom("Expected number, string, or null")),
        }
    }
}

/// WASM-safe serialization for non-optional large integers
///
/// Use with `#[serde(with = "wasm_safe_serde::u64_required")]`
pub mod u64_required {
    use serde::{Deserialize, Deserializer, Serializer};

    const MAX_SAFE_JS_INTEGER: u64 = 9007199254740991;

    pub fn serialize<S>(value: &u64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if *value > MAX_SAFE_JS_INTEGER {
            serializer.serialize_str(&value.to_string())
        } else {
            serializer.serialize_u64(*value)
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<u64, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde_json::Value;
        let value = Value::deserialize(deserializer)?;

        match value {
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    Ok(u)
                } else {
                    Err(serde::de::Error::custom("Invalid number for u64"))
                }
            }
            Value::String(s) => s
                .parse::<u64>()
                .map_err(|_| serde::de::Error::custom("Invalid string for u64")),
            _ => Err(serde::de::Error::custom("Expected number or string")),
        }
    }
}

/// WASM-safe serialization for i64 values (handles negative numbers)
///
/// Use with `#[serde(with = "wasm_safe_serde::i64")]`
pub mod i64 {
    use serde::{Deserialize, Deserializer, Serializer};

    const MAX_SAFE_JS_INTEGER: i64 = 9007199254740991;
    const MIN_SAFE_JS_INTEGER: i64 = -9007199254740991;

    pub fn serialize<S>(value: &i64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if *value > MAX_SAFE_JS_INTEGER || *value < MIN_SAFE_JS_INTEGER {
            serializer.serialize_str(&value.to_string())
        } else {
            serializer.serialize_i64(*value)
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<i64, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde_json::Value;
        let value = Value::deserialize(deserializer)?;

        match value {
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(i)
                } else {
                    Err(serde::de::Error::custom("Invalid number for i64"))
                }
            }
            Value::String(s) => s
                .parse::<i64>()
                .map_err(|_| serde::de::Error::custom("Invalid string for i64")),
            _ => Err(serde::de::Error::custom("Expected number or string")),
        }
    }
}

/// WASM-safe serialization for HashMap<String, u64> containing asset quantities
///
/// Use with `#[serde(with = "wasm_safe_serde::asset_map")]`
pub mod asset_map {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::{Map, Value};
    use std::collections::HashMap;

    const MAX_SAFE_JS_INTEGER: u64 = 9007199254740991;

    pub fn serialize<S>(value: &HashMap<String, u64>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(value.len()))?;
        for (k, v) in value {
            if *v > MAX_SAFE_JS_INTEGER {
                map.serialize_entry(k, &v.to_string())?;
            } else {
                map.serialize_entry(k, v)?;
            }
        }
        map.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<HashMap<String, u64>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let map = Map::deserialize(deserializer)?;
        let mut result = HashMap::new();

        for (key, value) in map {
            let parsed_value = match value {
                Value::Number(n) => {
                    if let Some(u) = n.as_u64() {
                        u
                    } else {
                        return Err(serde::de::Error::custom("Invalid number for u64"));
                    }
                }
                Value::String(s) => s
                    .parse::<u64>()
                    .map_err(|_| serde::de::Error::custom("Invalid string for u64"))?,
                _ => return Err(serde::de::Error::custom("Expected number or string")),
            };
            result.insert(key, parsed_value);
        }

        Ok(result)
    }
}

/// WASM-safe serialization for Vec<u64>
///
/// Use with `#[serde(with = "wasm_safe_serde::u64_vec")]`
pub mod u64_vec {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::Value;

    const MAX_SAFE_JS_INTEGER: u64 = 9007199254740991;

    pub fn serialize<S>(values: &Vec<u64>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(values.len()))?;
        for value in values {
            if *value > MAX_SAFE_JS_INTEGER {
                seq.serialize_element(&value.to_string())?;
            } else {
                seq.serialize_element(value)?;
            }
        }
        seq.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u64>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let values = Vec::<Value>::deserialize(deserializer)?;
        let mut result = Vec::new();

        for value in values {
            let parsed_value = match value {
                Value::Number(n) => {
                    if let Some(u) = n.as_u64() {
                        u
                    } else {
                        return Err(serde::de::Error::custom("Invalid number for u64"));
                    }
                }
                Value::String(s) => s
                    .parse::<u64>()
                    .map_err(|_| serde::de::Error::custom("Invalid string for u64"))?,
                _ => return Err(serde::de::Error::custom("Expected number or string")),
            };
            result.push(parsed_value);
        }

        Ok(result)
    }
}

/// WASM-safe serialization for non-optional u128 values
///
/// Token amounts. They are wei-scale and therefore 19+ digits, which is past
/// JavaScript's safe integer range, and past `u64` for anything above ~18.4
/// ether — so a price cannot live in a `u64` and does not need a 256-bit type
/// either, since `u128` reaches 3.4e38 wei.
///
/// Use with `#[serde(with = "wasm_safe_serde::u128_required")]`
pub mod u128_required {
    use serde::{Deserialize, Deserializer, Serializer};

    const MAX_SAFE_JS_INTEGER: u128 = 9007199254740991;

    pub fn serialize<S>(value: &u128, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        // Within the safe range the value fits `u64`, and is written as one: identical in
        // JSON, and MessagePack has no 128-bit integer — rmp-serde writes `serialize_u128`
        // as a byte array, which the `Value`-based reader below cannot take back.
        match u64::try_from(*value) {
            Ok(small) if *value <= MAX_SAFE_JS_INTEGER => serializer.serialize_u64(small),
            _ => serializer.serialize_str(&value.to_string()),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<u128, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde_json::Value;
        let value = Value::deserialize(deserializer)?;

        match value {
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    Ok(u128::from(u))
                } else {
                    // Past u64 the value still arrives as a literal, so fall back
                    // to its textual form rather than refusing it.
                    n.to_string()
                        .parse::<u128>()
                        .map_err(|_| serde::de::Error::custom("Invalid number for u128"))
                }
            }
            Value::String(s) => s
                .parse::<u128>()
                .map_err(|_| serde::de::Error::custom("Invalid string for u128")),
            _ => Err(serde::de::Error::custom("Expected number or string")),
        }
    }
}

/// WASM-safe serialization for optional u128 values
///
/// Use with `#[serde(with = "wasm_safe_serde::u128_option")]`
pub mod u128_option {
    use serde::{Deserialize, Deserializer, Serializer};

    const MAX_SAFE_JS_INTEGER: u128 = 9007199254740991;

    pub fn serialize<S>(value: &Option<u128>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            // As `u128_required`: a `u64` within the safe range, so MessagePack can carry it.
            Some(val) => match u64::try_from(*val) {
                Ok(small) if *val <= MAX_SAFE_JS_INTEGER => serializer.serialize_u64(small),
                _ => serializer.serialize_str(&val.to_string()),
            },
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<u128>, D::Error>
    where
        D: Deserializer<'de>,
    {
        use serde_json::Value;
        let value = Value::deserialize(deserializer)?;

        match value {
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    Ok(Some(u128::from(u)))
                } else {
                    n.to_string()
                        .parse::<u128>()
                        .map(Some)
                        .map_err(|_| serde::de::Error::custom("Invalid number for u128"))
                }
            }
            Value::String(s) => s
                .parse::<u128>()
                .map(Some)
                .map_err(|_| serde::de::Error::custom("Invalid string for u128")),
            Value::Null => Ok(None),
            _ => Err(serde::de::Error::custom("Expected number, string, or null")),
        }
    }
}

#[cfg(test)]
mod u128_tests {
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    struct Amounts {
        #[serde(with = "super::u128_required")]
        price: u128,
        #[serde(with = "super::u128_option")]
        fee: Option<u128>,
    }

    #[test]
    fn a_wei_scale_amount_survives_a_round_trip_from_a_string() {
        let json = r#"{"price":"227000000000000","fee":null}"#;
        let amounts: Amounts = serde_json::from_str(json).expect("Should deserialize");
        assert_eq!(amounts.price, 227_000_000_000_000);
        assert_eq!(amounts.fee, None);
    }

    #[test]
    fn a_price_above_u64_still_reads_and_writes_as_a_string() {
        // 1_000_000 ether in wei: past u64::MAX, so only u128 holds it.
        let price = 1_000_000_000_000_000_000_000_000_u128;
        assert!(price > u128::from(u64::MAX));

        let json = format!(r#"{{"price":"{}","fee":null}}"#, price);
        let amounts: Amounts = serde_json::from_str(&json).expect("Should deserialize");
        assert_eq!(amounts.price, price);

        let encoded = serde_json::to_string(&amounts).expect("Should serialize");
        assert!(
            encoded.contains(&format!("\"{}\"", price)),
            "a value past the safe integer range must be written as a string, got {encoded}"
        );
    }

    #[test]
    fn a_numeric_amount_is_accepted_too() {
        let json = r#"{"price":1000000,"fee":5}"#;
        let amounts: Amounts = serde_json::from_str(json).expect("Should deserialize");
        assert_eq!(amounts.price, 1_000_000);
        assert_eq!(amounts.fee, Some(5));
    }

    #[test]
    fn a_negative_amount_is_refused() {
        let json = r#"{"price":-1,"fee":null}"#;
        assert!(serde_json::from_str::<Amounts>(json).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;

    #[derive(Serialize, Deserialize)]
    struct TestStruct {
        #[serde(with = "u64_option")]
        optional_value: Option<u64>,
        #[serde(with = "u64_required")]
        required_value: u64,
        #[serde(with = "asset_map")]
        assets: HashMap<String, u64>,
        #[serde(with = "i64")]
        signed_value: i64,
    }

    #[test]
    fn test_large_numbers_serialized_as_strings() {
        let large_number = 12738606488933375_u64; // > MAX_SAFE_JS_INTEGER
        let small_number = 1_000_000_u64;

        let mut assets = HashMap::new();
        assets.insert("large_asset".to_string(), large_number);
        assets.insert("small_asset".to_string(), small_number);

        let test_data = TestStruct {
            optional_value: Some(large_number),
            required_value: large_number,
            assets,
            signed_value: 9223372036854775807i64, // i64::MAX - the problematic value
        };

        let json = serde_json::to_string(&test_data).expect("Should serialize successfully");

        // Large numbers should be serialized as strings
        assert!(
            json.contains(&format!("\"{}\"", large_number)),
            "Large numbers should be serialized as strings"
        );

        // Verify we can deserialize back
        let deserialized: TestStruct =
            serde_json::from_str(&json).expect("Should deserialize successfully");
        assert_eq!(deserialized.optional_value, Some(large_number));
        assert_eq!(deserialized.required_value, large_number);
        assert_eq!(deserialized.assets.get("large_asset"), Some(&large_number));
    }

    #[test]
    fn test_small_numbers_remain_numeric() {
        let small_number = 1_000_000_u64;

        let mut assets = HashMap::new();
        assets.insert("small_asset".to_string(), small_number);

        let test_data = TestStruct {
            optional_value: Some(small_number),
            required_value: small_number,
            assets,
            signed_value: -100_000i64, // Small negative number
        };

        let json = serde_json::to_string(&test_data).expect("Should serialize successfully");

        // Small numbers should remain as numbers, not strings
        assert!(
            json.contains(&small_number.to_string())
                && !json.contains(&format!("\"{}\"", small_number)),
            "Small numbers should remain as numbers"
        );
    }

    #[test]
    fn test_u64_vec_serialization() {
        #[derive(Serialize, Deserialize)]
        struct TestVec {
            #[serde(with = "u64_vec")]
            role_ids: Vec<u64>,
        }

        let large_role_id = 1317858678782820400_u64; // Discord role ID > MAX_SAFE_JS_INTEGER
        let small_role_id = 123456_u64;

        let test_data = TestVec {
            role_ids: vec![large_role_id, small_role_id, large_role_id],
        };

        let json = serde_json::to_string(&test_data).expect("Should serialize successfully");

        // Large numbers should be serialized as strings
        assert!(
            json.contains(&format!("\"{}\"", large_role_id)),
            "Large role IDs should be serialized as strings"
        );

        // Small numbers should remain as numbers
        assert!(
            json.contains(&small_role_id.to_string())
                && !json.contains(&format!("\"{}\"", small_role_id)),
            "Small role IDs should remain as numbers"
        );

        // Verify we can deserialize back
        let deserialized: TestVec =
            serde_json::from_str(&json).expect("Should deserialize successfully");
        assert_eq!(deserialized.role_ids.len(), 3);
        assert_eq!(deserialized.role_ids[0], large_role_id);
        assert_eq!(deserialized.role_ids[1], small_role_id);
        assert_eq!(deserialized.role_ids[2], large_role_id);
    }

    #[test]
    fn test_u64_vec_deserialize_mixed_formats() {
        #[derive(Serialize, Deserialize)]
        struct TestVec {
            #[serde(with = "u64_vec")]
            role_ids: Vec<u64>,
        }

        // Test deserializing JSON with mixed number and string formats
        let json = r#"{"role_ids":["1317858678782820400",123456,"9999999999999999999"]}"#;
        let deserialized: TestVec =
            serde_json::from_str(json).expect("Should deserialize successfully");

        assert_eq!(deserialized.role_ids.len(), 3);
        assert_eq!(deserialized.role_ids[0], 1317858678782820400);
        assert_eq!(deserialized.role_ids[1], 123456);
        assert_eq!(deserialized.role_ids[2], 9999999999999999999);
    }
}
