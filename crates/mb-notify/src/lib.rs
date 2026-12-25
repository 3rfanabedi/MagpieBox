//! Notification channels, routing and escalation.
//!
//! This crate only knows how to deliver one [`Notification`] over one channel
//! and how long to wait before retrying. Deciding *who* gets *which* event
//! (routes, recipients) and persisting delivery attempts belongs to the hub.

pub mod chat;
pub mod email;
pub mod outbound;
pub mod push;
pub mod retry;
pub mod snmp;
pub mod webhook;

use serde::Serialize;

/// What is delivered. Built by the hub from a stored event.
#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    /// Unique per delivery attempt chain, so receivers can de-duplicate.
    pub delivery_id: String,
    /// Event sequence number on the originating hub.
    pub seq: i64,
    pub event_type: String,
    pub severity: String,
    pub site: String,
    /// RFC 3339.
    pub occurred_at: String,
    pub title: String,
    pub body: String,
    pub payload: serde_json::Value,
}

/// Why a delivery failed, and whether trying again can help.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SendError {
    pub retryable: bool,
    pub message: String,
}

impl SendError {
    pub fn retryable(message: impl Into<String>) -> Self {
        SendError {
            retryable: true,
            message: message.into(),
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        SendError {
            retryable: false,
            message: message.into(),
        }
    }
}
