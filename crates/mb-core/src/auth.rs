//! Roles and permissions (plan B.5 `users`, B.10 RBAC).

use serde::{Deserialize, Serialize};

/// A user's or API token's role. Ordered from least to most privileged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Viewer,
    Operator,
    Admin,
}

/// Something a request wants to do. Every state-changing endpoint maps to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    /// Read dashboards, events, inventory.
    Read,
    /// Read the audit log.
    ReadAudit,
    /// Trigger test events and other non-destructive operations.
    Operate,
    /// Manage notification channels, recipients and routes.
    ManageNotifications,
    /// Manage users and API tokens of other users.
    ManageUsers,
    /// Lock or unlock the vault, change vault settings.
    ManageVault,
    /// Approve/format disks, allow rules, retire, release quarantine.
    ManageDisks,
    /// Eject disks and other non-destructive disk operations.
    OperateDisks,
    /// Create and change backup sources and retention policies (the hub
    /// reads source paths as root).
    ManageSources,
    /// Run backups now, cancel jobs.
    RunJobs,
    /// Restore snapshots onto the hub's filesystem.
    Restore,
    /// Enrol, rename and revoke agents (they run commands on other
    /// machines as root).
    ManageAgents,
    /// Pair with other hubs and choose what they may see and use.
    ManagePeers,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Operator, Role::Admin];

    pub fn allows(self, permission: Permission) -> bool {
        use Permission::*;
        match permission {
            Read => true,
            Operate | OperateDisks | RunJobs => self >= Role::Operator,
            ReadAudit | ManageNotifications | ManageUsers | ManageVault | ManageDisks
            | ManageSources | Restore | ManageAgents | ManagePeers => self == Role::Admin,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
            Role::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_round_trips_through_str() {
        for role in Role::ALL {
            assert_eq!(Role::parse(role.as_str()), Some(role));
        }
        assert_eq!(Role::parse("root"), None);
    }

    #[test]
    fn permission_matrix() {
        use Permission::*;
        let all = [
            Read,
            ReadAudit,
            Operate,
            ManageNotifications,
            ManageUsers,
            ManageVault,
            ManageDisks,
            OperateDisks,
            ManageSources,
            RunJobs,
            Restore,
        ];
        for p in all {
            assert!(Role::Admin.allows(p), "admin must allow {p:?}");
        }
        assert!(Role::Viewer.allows(Read));
        for p in [
            ReadAudit,
            Operate,
            ManageNotifications,
            ManageUsers,
            ManageVault,
        ] {
            assert!(!Role::Viewer.allows(p), "viewer must not allow {p:?}");
        }
        assert!(!Role::Viewer.allows(OperateDisks) && !Role::Viewer.allows(ManageDisks));
        assert!(Role::Operator.allows(OperateDisks) && !Role::Operator.allows(ManageDisks));
        assert!(Role::Operator.allows(Operate) && Role::Operator.allows(RunJobs));
        assert!(!Role::Viewer.allows(RunJobs));
        for p in [ManageSources, Restore] {
            assert!(!Role::Operator.allows(p), "operator must not allow {p:?}");
        }
        for p in [ReadAudit, ManageNotifications, ManageUsers, ManageVault] {
            assert!(!Role::Operator.allows(p), "operator must not allow {p:?}");
        }
    }

    #[test]
    fn higher_roles_allow_everything_lower_roles_allow() {
        use Permission::*;
        let all = [
            Read,
            ReadAudit,
            Operate,
            ManageNotifications,
            ManageUsers,
            ManageVault,
            ManageDisks,
            OperateDisks,
            ManageSources,
            RunJobs,
            Restore,
        ];
        for lower in Role::ALL {
            for higher in Role::ALL.into_iter().filter(|r| *r >= lower) {
                for p in all {
                    assert!(!lower.allows(p) || higher.allows(p));
                }
            }
        }
    }
}
