use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Api, Result, ops::encode};

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
pub struct Pick {
    pub query: String,
    pub key: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct SearchOpened {
    /// What was chosen before and for what, most used first.
    pub picks: Vec<Pick>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct FoundFile {
    /// Starts with `~/`.
    pub path: String,
    pub name: String,
    pub folder: bool,
    #[serde(rename = "type")]
    pub mime: String,
}

/// Something an app added to search, like a note.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct FoundItem {
    pub app: String,
    pub title: String,
    pub detail: Option<String>,
    pub route: String,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct SearchAnswer {
    /// Whether every file has been looked at and apps have caught up. Until then, asking again may find more.
    pub ready: bool,
    pub files: Vec<FoundFile>,
    pub items: Vec<FoundItem>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct SearchApp {
    pub id: String,
    pub name: String,
    pub on: bool,
}

#[derive(Deserialize, Clone, Debug)]
pub struct SearchSettings {
    pub files: bool,
    pub apps: Vec<SearchApp>,
}

impl Api {
    pub async fn open_search(&self) -> Result<SearchOpened> {
        self.post("/search/open", json!({})).await
    }

    pub async fn search(&self, query: &str) -> Result<SearchAnswer> {
        self.get(&format!("/search?q={}", encode(query))).await
    }

    pub async fn pick(&self, pick: &Pick) -> Result<Value> {
        self.post("/search/picks", pick).await
    }

    pub async fn forget_picks(&self) -> Result<Value> {
        self.delete("/search/picks").await
    }

    pub async fn search_settings(&self) -> Result<SearchSettings> {
        self.get("/search/settings").await
    }

    pub async fn set_search_files(&self, on: bool) -> Result<Value> {
        self.put("/search/settings", json!({ "files": on })).await
    }

    pub async fn set_search_app(&self, app: &str, on: bool) -> Result<Value> {
        self.put("/search/settings", json!({ "apps": { app: on } })).await
    }
}
