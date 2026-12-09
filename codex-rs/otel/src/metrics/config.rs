use crate::config::OtelExporter;
use crate::config::StatsigMetricsSettings;
use crate::metrics::Result;
use crate::metrics::names::API_CALL_COUNT_METRIC;
use crate::metrics::names::API_CALL_DURATION_METRIC;
use crate::metrics::names::EXEC_SERVER_CLIENT_REQUEST_COUNT_METRIC;
use crate::metrics::names::RESPONSES_API_ENGINE_IAPI_TTFT_DURATION_METRIC;
use crate::metrics::names::RESPONSES_API_ENGINE_SERVICE_TBT_DURATION_METRIC;
use crate::metrics::names::RESPONSES_API_ENGINE_SERVICE_TTFT_DURATION_METRIC;
use crate::metrics::names::TOOL_CALL_COUNT_METRIC;
use crate::metrics::names::TOOL_CALL_DURATION_METRIC;
use crate::metrics::names::TURN_COST_MICROUSD_METRIC;
use crate::metrics::names::TURN_TOKEN_USAGE_METRIC;
use crate::metrics::validation::validate_tag_key;
use crate::metrics::validation::validate_tag_value;
use opentelemetry_sdk::metrics::MeterProviderBuilder;
use opentelemetry_sdk::metrics::PeriodicReader;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

const CONVERSATION_TURN_COUNT_METRIC: &str = "codex.conversation.turn.count";

// Metrics intentionally not sent through Codex's built-in Statsig route.
// Keep this as an exact-name list so custom OTLP exporters still receive them.
pub(super) const STATSIG_DISABLED_METRICS: &[&str] = &[
    API_CALL_COUNT_METRIC,
    API_CALL_DURATION_METRIC,
    CONVERSATION_TURN_COUNT_METRIC,
    // Caller-side executor volume belongs in configured observability collectors.
    EXEC_SERVER_CLIENT_REQUEST_COUNT_METRIC,
    RESPONSES_API_ENGINE_IAPI_TTFT_DURATION_METRIC,
    RESPONSES_API_ENGINE_SERVICE_TBT_DURATION_METRIC,
    RESPONSES_API_ENGINE_SERVICE_TTFT_DURATION_METRIC,
    TOOL_CALL_COUNT_METRIC,
    TOOL_CALL_DURATION_METRIC,
    TURN_COST_MICROUSD_METRIC,
    TURN_TOKEN_USAGE_METRIC,
];

type AttachPeriodicReader =
    dyn Fn(MeterProviderBuilder, Option<Duration>) -> MeterProviderBuilder + Send + Sync;

#[derive(Clone)]
pub enum MetricsExporter {
    Otlp(OtelExporter),
    InMemory(Arc<AttachPeriodicReader>),
}

impl fmt::Debug for MetricsExporter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Otlp(exporter) => formatter.debug_tuple("Otlp").field(exporter).finish(),
            Self::InMemory(_) => formatter.write_str("InMemory"),
        }
    }
}

impl MetricsExporter {
    pub(crate) fn in_memory(exporter: impl PushMetricExporter + Clone) -> Self {
        Self::InMemory(Arc::new(move |provider, interval| {
            with_periodic_reader(provider, exporter.clone(), interval)
        }))
    }
}

#[derive(Clone, Debug)]
pub struct MetricsConfig {
    pub(crate) http_client_factory: codex_http_client::HttpClientFactory,
    pub(crate) environment: String,
    pub(crate) service_name: String,
    pub(crate) service_version: String,
    pub(crate) exporter: MetricsExporter,
    pub(crate) export_interval: Option<Duration>,
    pub(crate) runtime_reader: bool,
    pub(super) statsig_settings: Option<StatsigMetricsSettings>,
    pub(crate) default_tags: BTreeMap<String, String>,
}

impl MetricsConfig {
    pub fn with_http_client_factory(
        mut self,
        factory: codex_http_client::HttpClientFactory,
    ) -> Self {
        self.http_client_factory = factory;
        self
    }

    pub fn otlp(
        environment: impl Into<String>,
        service_name: impl Into<String>,
        service_version: impl Into<String>,
        exporter: OtelExporter,
    ) -> Self {
        let environment = environment.into();
        let statsig_settings =
            matches!(exporter, OtelExporter::Statsig).then(|| StatsigMetricsSettings {
                environment: environment.clone(),
            });
        Self {
            http_client_factory: codex_http_client::HttpClientFactory::new(
                codex_http_client::OutboundProxyPolicy::ReqwestDefault,
            ),
            environment,
            service_name: service_name.into(),
            service_version: service_version.into(),
            exporter: MetricsExporter::Otlp(exporter),
            export_interval: None,
            runtime_reader: false,
            statsig_settings,
            default_tags: BTreeMap::new(),
        }
    }

    /// Create an in-memory config (used in tests).
    pub fn in_memory(
        environment: impl Into<String>,
        service_name: impl Into<String>,
        service_version: impl Into<String>,
        exporter: impl PushMetricExporter + Clone,
    ) -> Self {
        Self {
            http_client_factory: codex_http_client::HttpClientFactory::new(
                codex_http_client::OutboundProxyPolicy::ReqwestDefault,
            ),
            environment: environment.into(),
            service_name: service_name.into(),
            service_version: service_version.into(),
            exporter: MetricsExporter::in_memory(exporter),
            export_interval: None,
            runtime_reader: false,
            statsig_settings: None,
            default_tags: BTreeMap::new(),
        }
    }

    /// Override the interval between periodic metric exports.
    pub fn with_export_interval(mut self, interval: Duration) -> Self {
        self.export_interval = Some(interval);
        self
    }

    /// Enable a manual reader for on-demand runtime snapshots.
    pub fn with_runtime_reader(mut self) -> Self {
        self.runtime_reader = true;
        self
    }

    /// Add a default tag that will be sent with every metric.
    pub fn with_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Result<Self> {
        let key = key.into();
        let value = value.into();
        validate_tag_key(&key)?;
        validate_tag_value(&value)?;
        self.default_tags.insert(key, value);
        Ok(self)
    }
}

pub(super) fn with_periodic_reader(
    provider: MeterProviderBuilder,
    exporter: impl PushMetricExporter,
    interval: Option<Duration>,
) -> MeterProviderBuilder {
    let mut reader = PeriodicReader::builder(exporter);
    if let Some(interval) = interval {
        reader = reader.with_interval(interval);
    }
    provider.with_reader(reader.build())
}
