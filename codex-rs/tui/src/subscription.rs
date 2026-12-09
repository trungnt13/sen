//! Subscription labels for TUI surfaces, preserving status-specific plan detail.

use codex_protocol::account::PlanType;
use codex_protocol::auth::KnownPlan;

pub(crate) enum SubscriptionDisplay {
    Status,
}

impl SubscriptionDisplay {
    pub(crate) fn label(&self, plan: PlanType) -> &'static str {
        let Self::Status = self;
        match plan {
            PlanType::Free => "Free",
            PlanType::Go => "Go",
            PlanType::Plus => "Plus",
            PlanType::Pro => "Pro 200",
            PlanType::ProLite => "Pro 100",
            PlanType::ProMax => "Pro 500",
            PlanType::Team | PlanType::SelfServeBusinessUsageBased => "Business",
            PlanType::Business => "Enterprise",
            PlanType::SelfServeBusinessProLite => "Business Premium",
            PlanType::EnterpriseCbpAutomation => "Enterprise (Automation)",
            PlanType::Enterprise | PlanType::Ent26 | PlanType::EnterpriseCbpUsageBased => {
                "Enterprise"
            }
            PlanType::Edu => "Edu",
            PlanType::EduPlus => "Edu Plus",
            PlanType::EduPro => "Edu Pro",
            PlanType::HcConsumption => KnownPlan::HcConsumption.display_name(),
            PlanType::Law => KnownPlan::Law.display_name(),
            PlanType::FinServ => KnownPlan::FinServ.display_name(),
            PlanType::Sci => KnownPlan::Sci.display_name(),
            PlanType::SciPlus => KnownPlan::SciPlus.display_name(),
            PlanType::Unknown => "Unknown",
        }
    }
}
