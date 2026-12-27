//! A build without the `faces` feature names nobody.
use super::focus::ScenePermission;
use super::server::Server;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

pub(super) struct Scenes;

impl Scenes {
    pub(super) fn at(&self, _: f64) -> Vec<Uuid> {
        Vec::new()
    }
}

pub(super) struct Scout;

impl Scout {
    pub(super) fn start(_: &Arc<Server>, _: &Path, _: &str, _: &ScenePermission) -> Option<Self> {
        None
    }

    pub(super) fn prepare_library(&self, _: bool) {}
}

pub(super) fn wake() {}

pub fn people_on_screen(_: &str, _: f64) -> Option<Value> {
    None
}
