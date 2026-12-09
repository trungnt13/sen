use crate::aws_sigv4::ProxySecretSource;
use anyhow::Result;
use anyhow::anyhow;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BodySecretReplacement {
    pub placeholder: String,
    pub secret: ProxySecretSource,
}

/// Exact opaque placeholders scoped by their enclosing host/method/path MITM hook.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BodySecretSubstitutionConfig {
    pub replacements: Vec<BodySecretReplacement>,
    #[serde(default = "https_port")]
    pub port: u16,
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: usize,
}

pub(crate) fn https_port() -> u16 {
    443
}
pub(crate) fn default_max_body_bytes() -> usize {
    8 * 1024 * 1024
}

impl BodySecretSubstitutionConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.port == 0
            || self.max_body_bytes > 16 * 1024 * 1024
            || self.replacements.is_empty()
            || self.replacements.len() > 32
        {
            return Err(anyhow!(
                "invalid body substitution port, bindings, or limit (maximum 16 MiB)"
            ));
        }
        for (index, replacement) in self.replacements.iter().enumerate() {
            if !(16..=256).contains(&replacement.placeholder.len())
                || !replacement.placeholder.is_ascii()
            {
                return Err(anyhow!(
                    "body placeholders must be opaque ASCII markers of 16 to 256 bytes"
                ));
            }
            replacement.secret.validate()?;
            if self.replacements[..index].iter().any(|previous| {
                previous.placeholder.contains(&replacement.placeholder)
                    || replacement.placeholder.contains(&previous.placeholder)
            }) {
                return Err(anyhow!("body substitution bindings overlap"));
            }
        }
        Ok(())
    }
}
