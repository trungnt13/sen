use std::future::Future;
use std::pin::Pin;

#[derive(Debug, PartialEq)]
pub struct AnalyticsTransportEvent {
    pub event_type: &'static str,
    pub payload: serde_json::Value,
    pub product_sku: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalyticsEventDelivery {
    Http,
    Handled,
}

pub trait AnalyticsEventTransport: Send + Sync {
    fn selects(&self, event_type: &str) -> bool;

    fn publish(
        &self,
        event: AnalyticsTransportEvent,
    ) -> Pin<Box<dyn Future<Output = AnalyticsEventDelivery> + Send + '_>>;
}
