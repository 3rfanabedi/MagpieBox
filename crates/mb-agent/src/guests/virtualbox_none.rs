//! VirtualBox on a system where the agent cannot reach it: on Windows,
//! VirtualBox keeps each user's VMs in that user's own VBoxSVC, which the
//! agent (running as SYSTEM) does not see. Back up such VMs' folders as
//! files with the VMs shut down.

use mb_proto::guest::{Guest, GuestRestore};

use super::{GuestRef, Prepared, RestoreCtx};
use crate::Agent;

const NOT_HERE: &str = "VirtualBox VMs are backed up by the Linux agent only";

#[derive(Debug)]
pub struct Pending;

pub async fn list() -> Option<Result<Vec<Guest>, String>> {
    None
}

pub async fn prepare(
    _agent: &Agent,
    _g: &GuestRef<'_>,
    _say: &(dyn Fn(String) + Sync),
) -> Result<Prepared, String> {
    Err(NOT_HERE.into())
}

pub async fn finish(_p: Pending, _say: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    Ok(())
}

pub async fn restore(_ctx: &RestoreCtx<'_>, _g: &GuestRestore) -> Result<String, String> {
    Err(NOT_HERE.into())
}
