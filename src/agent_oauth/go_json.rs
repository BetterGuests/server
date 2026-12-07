use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

pub(crate) fn first_object<T: DeserializeOwned + Default>(bytes: &[u8]) -> Option<T> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    from_value(Value::deserialize(&mut deserializer).ok()?)
}

pub(crate) fn object<T: DeserializeOwned + Default>(bytes: &[u8]) -> Option<T> {
    from_value(serde_json::from_slice(bytes).ok()?)
}

fn from_value<T: DeserializeOwned + Default>(value: Value) -> Option<T> {
    match value {
        Value::Null => Some(T::default()),
        Value::Object(fields) => {
            let folded: Map<String, Value> = fields
                .into_iter()
                .map(|(name, field)| (name.to_lowercase(), field))
                .collect();
            serde_json::from_value(Value::Object(folded)).ok()
        }
        _ => None,
    }
}
