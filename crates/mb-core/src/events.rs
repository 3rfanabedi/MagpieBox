//! Event types (plan B.8) and pattern matching used by notification routes.

use serde::{Deserialize, Serialize};

/// How urgent an event is. Routes can filter on a minimum severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }

    pub fn parse(s: &str) -> Option<Severity> {
        [Severity::Info, Severity::Warning, Severity::Critical]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// Event types known so far (Phases 1–3). Later phases add the rest of plan B.8.
/// Stored as dotted strings (`system.test`), so new types never need a
/// schema change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventType {
    SystemTest,
    SystemError,
    SystemStarted,
    VaultLocked,
    VaultUnlocked,
    UserLoginFailed,
    RecoveryKitExported,
    PeerPairingRequested,
    PeerLinked,
    PeerRemoved,
    PeerUnreachable,
    PeerReachable,
    PeerPaused,
    PeerResumed,
    PeerApprovalRequested,
    DiskDetectedNew,
    DiskDetectedForeign,
    DiskNotEligible,
    DiskRegistered,
    DiskFormatFailed,
    DiskPluggedIn,
    DiskUnplugged,
    DiskEjectSafe,
    DiskQuarantined,
    DiskHardwareChanged,
    DiskSmartWarning,
    /// A disk tool (surface scan, filesystem check, erase test) ended.
    DiskCheckFinished,
    JobStarted,
    JobSucceeded,
    JobPartial,
    JobFailed,
    JobCancelled,
    VerifyFailed,
    RetentionPruned,
    RestoreDone,
    DiskRequested,
    DiskRequestReminder,
    DiskRequestEscalated,
    DiskNotRequested,
    JobMissed,
    JobUnplaceable,
    DestinationUnreachable,
    DestinationReachable,
    AgentEnrolled,
    AgentOffline,
    AgentOnline,
    AgentRevoked,
    AgentCertRenewed,
    AgentCertExpiring,
    AgentUpgraded,
    AgentUpgradeFailed,
    UpdateAvailable,
    UpdateWithdrawn,
    FallbackUsed,
    FallbackSkipped,
    SnapshotsMoved,
    CopiesBelowRule,
    CopiesRuleMet,
    DrillPassed,
    DrillFailed,
    HubBackupFailed,
    HubRestored,
}

impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            EventType::SystemTest => "system.test",
            EventType::SystemError => "system.error",
            EventType::SystemStarted => "system.started",
            EventType::VaultLocked => "vault.locked",
            EventType::VaultUnlocked => "vault.unlocked",
            EventType::UserLoginFailed => "user.login_failed",
            EventType::RecoveryKitExported => "vault.recovery_kit_exported",
            EventType::PeerPairingRequested => "peer.pairing_requested",
            EventType::PeerLinked => "peer.linked",
            EventType::PeerRemoved => "peer.removed",
            EventType::PeerUnreachable => "peer.unreachable",
            EventType::PeerReachable => "peer.reachable",
            EventType::PeerPaused => "peer.paused",
            EventType::PeerResumed => "peer.resumed",
            EventType::PeerApprovalRequested => "peer.approval_requested",
            EventType::DiskDetectedNew => "disk.detected_new",
            EventType::DiskDetectedForeign => "disk.detected_foreign",
            EventType::DiskNotEligible => "disk.not_eligible",
            EventType::DiskRegistered => "disk.registered",
            EventType::DiskFormatFailed => "disk.format_failed",
            EventType::DiskPluggedIn => "disk.plugged_in",
            EventType::DiskUnplugged => "disk.unplugged",
            EventType::DiskEjectSafe => "disk.eject_safe",
            EventType::DiskQuarantined => "disk.quarantined",
            EventType::DiskHardwareChanged => "disk.hardware_changed",
            EventType::DiskSmartWarning => "disk.smart_warning",
            EventType::DiskCheckFinished => "disk.check_finished",
            EventType::JobStarted => "job.started",
            EventType::JobSucceeded => "job.succeeded",
            EventType::JobPartial => "job.partial",
            EventType::JobFailed => "job.failed",
            EventType::JobCancelled => "job.cancelled",
            EventType::VerifyFailed => "verify.failed",
            EventType::RetentionPruned => "retention.pruned",
            EventType::RestoreDone => "restore.done",
            EventType::DiskRequested => "disk.requested",
            EventType::DiskRequestReminder => "disk.request_reminder",
            EventType::DiskRequestEscalated => "disk.request_escalated",
            EventType::DiskNotRequested => "disk.not_requested",
            EventType::JobMissed => "job.missed",
            EventType::JobUnplaceable => "job.unplaceable",
            EventType::DestinationUnreachable => "destination.unreachable",
            EventType::DestinationReachable => "destination.reachable",
            EventType::AgentEnrolled => "agent.enrolled",
            EventType::AgentOffline => "agent.offline",
            EventType::AgentOnline => "agent.online",
            EventType::AgentRevoked => "agent.revoked",
            EventType::AgentCertRenewed => "agent.cert_renewed",
            EventType::AgentCertExpiring => "agent.cert_expiring",
            EventType::AgentUpgraded => "agent.upgraded",
            EventType::AgentUpgradeFailed => "agent.upgrade_failed",
            EventType::UpdateAvailable => "update.available",
            EventType::UpdateWithdrawn => "update.withdrawn",
            EventType::FallbackUsed => "fallback.used",
            EventType::FallbackSkipped => "fallback.skipped",
            EventType::SnapshotsMoved => "fallback.moved",
            EventType::CopiesBelowRule => "copies.below_rule",
            EventType::CopiesRuleMet => "copies.rule_met",
            EventType::DrillPassed => "drill.passed",
            EventType::DrillFailed => "drill.failed",
            EventType::HubBackupFailed => "hub_backup.failed",
            EventType::HubRestored => "hub.restored",
        }
    }

    pub fn default_severity(self) -> Severity {
        match self {
            EventType::SystemError
            | EventType::DiskQuarantined
            | EventType::DiskFormatFailed
            | EventType::VerifyFailed
            | EventType::DrillFailed => Severity::Critical,
            EventType::VaultLocked
            | EventType::UserLoginFailed
            | EventType::RecoveryKitExported
            | EventType::PeerPairingRequested
            | EventType::PeerUnreachable
            | EventType::PeerPaused
            | EventType::PeerApprovalRequested
            | EventType::DiskHardwareChanged
            | EventType::DiskSmartWarning
            | EventType::JobPartial
            | EventType::JobFailed
            | EventType::DiskRequestEscalated
            | EventType::JobMissed
            | EventType::JobUnplaceable
            | EventType::DestinationUnreachable
            | EventType::AgentOffline
            | EventType::AgentCertExpiring
            | EventType::AgentUpgradeFailed
            | EventType::UpdateWithdrawn
            | EventType::FallbackSkipped
            | EventType::CopiesBelowRule
            | EventType::HubBackupFailed
            | EventType::HubRestored => Severity::Warning,
            _ => Severity::Info,
        }
    }
}

/// A route pattern: `*` (everything), `prefix.*` (a whole family such as
/// `job.*`), or an exact type (`disk.quarantined`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventPattern(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid event pattern {0:?}: use `*`, `family.*` or an exact type like `job.failed`")]
pub struct InvalidPattern(pub String);

impl EventPattern {
    pub fn parse(s: &str) -> Result<Self, InvalidPattern> {
        let valid_segment = |seg: &str| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        };
        let ok = if s == "*" {
            true
        } else if let Some(prefix) = s.strip_suffix(".*") {
            prefix.split('.').all(valid_segment)
        } else {
            s.split('.').all(valid_segment) && s.contains('.')
        };
        if ok {
            Ok(EventPattern(s.to_string()))
        } else {
            Err(InvalidPattern(s.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn matches(&self, event_type: &str) -> bool {
        if self.0 == "*" {
            return true;
        }
        match self.0.strip_suffix(".*") {
            Some(prefix) => event_type
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.')),
            None => self.0 == event_type,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_matching() {
        let p = |s| EventPattern::parse(s).unwrap();
        assert!(p("*").matches("job.failed"));
        assert!(p("job.*").matches("job.failed"));
        assert!(p("job.*").matches("job.reminder.sent"));
        assert!(!p("job.*").matches("jobs.failed"));
        assert!(!p("job.*").matches("job"));
        assert!(p("disk.quarantined").matches("disk.quarantined"));
        assert!(!p("disk.quarantined").matches("disk.quarantined2"));
    }

    #[test]
    fn invalid_patterns_rejected() {
        for bad in [
            "", "job", "job.", "*.failed", "Job.*", "job.**", "job .x", ".*",
        ] {
            assert!(
                EventPattern::parse(bad).is_err(),
                "{bad:?} should be invalid"
            );
        }
    }

    #[test]
    fn severity_order_and_names() {
        assert!(Severity::Critical > Severity::Warning);
        assert!(Severity::Warning > Severity::Info);
        for s in [Severity::Info, Severity::Warning, Severity::Critical] {
            assert_eq!(Severity::parse(s.as_str()), Some(s));
        }
    }
}
