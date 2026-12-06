use crate::GEMINI_PROVIDER_ID;
use crate::ModelProviderInfo;
use crate::WireApi;
use serde::Deserialize;
use serde::Deserializer;
use serde::de::DeserializeSeed;
use serde::de::IgnoredAny;
use serde::de::IntoDeserializer;
use serde::de::MapAccess;
use serde::de::Visitor;
use serde::de::value::MapAccessDeserializer;
use std::fmt;

/// Reads a configured provider using the ID that owns its definition.
pub struct ModelProviderConfigById<'a>(pub &'a str);

impl<'de> DeserializeSeed<'de> for ModelProviderConfigById<'_> {
    type Value = ModelProviderInfo;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.0 == GEMINI_PROVIDER_ID {
            deserializer.deserialize_map(GeminiConfig)
        } else {
            ModelProviderInfo::deserialize(deserializer)
        }
    }
}

struct GeminiConfig;

impl<'de> Visitor<'de> for GeminiConfig {
    type Value = ModelProviderInfo;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a Gemini model provider definition")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        let mut provider =
            ModelProviderInfo::deserialize(MapAccessDeserializer::new(WithoutWireApi(map)))?;
        provider.wire_api = WireApi::GeminiInteractions;
        Ok(provider)
    }
}

// Keep other fields on the original deserializer so strict config can still report typos.
struct WithoutWireApi<A>(A);

impl<'de, A: MapAccess<'de>> MapAccess<'de> for WithoutWireApi<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        // Consume this known field without triggering serde_ignored's unknown-field callback.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireApiPlaceholder {
            Any(IgnoredAny),
        }

        while let Some(key) = self.0.next_key::<String>()? {
            if key != "wire_api" {
                return seed.deserialize(key.into_deserializer()).map(Some);
            }
            self.0.next_value::<WireApiPlaceholder>()?;
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.next_value_seed(seed)
    }
}
