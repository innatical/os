use serde_json::{Value, json};

use crate::{Api, FileEntry, FilesUsage, Listing, Places, Result, Trashed, ops::encode};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilesAt {
    pub server: Option<String>,
    pub system: bool,
}

fn query(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

impl Api {
    fn files_path(&self, at: &FilesAt, path: &str) -> String {
        let routed = self.on(at.server.as_deref(), path);
        if !at.system {
            return routed;
        }
        format!(
            "{routed}{}system=1",
            if routed.contains('?') { "&" } else { "?" }
        )
    }

    fn files_route(&self, at: &FilesAt, path: &str) -> String {
        self.on(at.server.as_deref(), path)
    }

    pub async fn files(&self, at: &FilesAt, path: &str) -> Result<Listing> {
        self.get(&self.files_path(at, &format!("/files?{}", query(&[("path", path)]))))
            .await
    }

    pub async fn search_files(&self, at: &FilesAt, path: &str, q: &str) -> Result<Vec<FileEntry>> {
        self.get(&self.files_path(
            at,
            &format!("/files/search?{}", query(&[("path", path), ("q", q)])),
        ))
        .await
    }

    pub async fn files_usage(&self, at: &FilesAt, path: &str) -> Result<Option<FilesUsage>> {
        self.get(&self.files_path(at, &format!("/files/usage?{}", query(&[("path", path)]))))
            .await
    }

    pub async fn file_places(&self, at: &FilesAt) -> Result<Places> {
        self.get(&self.files_route(at, "/files/places")).await
    }

    pub async fn create_folder(&self, at: &FilesAt, path: &str) -> Result<Value> {
        self.post(
            &self.files_path(at, "/files/folder"),
            json!({ "path": path }),
        )
        .await
    }

    pub async fn move_file(
        &self,
        at: &FilesAt,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<Value> {
        self.post(
            &self.files_path(at, "/files/move"),
            json!({ "from": from, "to": to, "replace": replace }),
        )
        .await
    }

    pub async fn copy_file(
        &self,
        at: &FilesAt,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<Value> {
        self.post(
            &self.files_path(at, "/files/copy"),
            json!({ "from": from, "to": to, "replace": replace }),
        )
        .await
    }

    pub async fn import_files(
        &self,
        at: &FilesAt,
        from: &str,
        paths: &[String],
        to: &str,
        remove: bool,
    ) -> Result<Value> {
        self.post(
            &self.files_path(at, "/files/import"),
            json!({ "server": from, "paths": paths, "to": to, "remove": remove }),
        )
        .await
    }

    pub async fn trash_files(&self, at: &FilesAt, paths: &[String]) -> Result<Value> {
        self.post(
            &self.files_path(at, "/files/trash"),
            json!({ "paths": paths }),
        )
        .await
    }

    pub async fn trashed(&self, at: &FilesAt) -> Result<Vec<Trashed>> {
        self.get(&self.files_route(at, "/files/trash")).await
    }

    pub async fn restore_trashed(&self, at: &FilesAt, id: &str) -> Result<Value> {
        self.post(
            &self.files_path(at, &format!("/files/trash/{id}/restore")),
            json!({}),
        )
        .await
    }

    pub async fn delete_trashed(&self, at: &FilesAt, id: &str) -> Result<Value> {
        self.delete(&self.files_route(at, &format!("/files/trash/{id}")))
            .await
    }

    pub async fn empty_trash(&self, at: &FilesAt) -> Result<Value> {
        self.delete(&self.files_route(at, "/files/trash")).await
    }

    pub async fn upload_file(
        &self,
        at: &FilesAt,
        path: &str,
        bytes: Vec<u8>,
        replace: bool,
    ) -> Result<Value> {
        let mut params = vec![("path", path)];
        if replace {
            params.push(("replace", "true"));
        }
        self.put_bytes(
            &self.files_path(at, &format!("/files/content?{}", query(&params))),
            bytes,
        )
        .await
    }

    pub async fn file_bytes(
        &self,
        at: &FilesAt,
        path: &str,
        limit: Option<usize>,
    ) -> Result<Vec<u8>> {
        self.bytes(
            &self.files_path(at, &format!("/files/content?{}", query(&[("path", path)]))),
            limit,
        )
        .await
    }

    /// A picture cut and shrunk to fill this many pixels across and down.
    pub async fn picture(&self, at: &FilesAt, path: &str, (across, down): (u32, u32)) -> Result<Vec<u8>> {
        let query = query(&[("path", path), ("across", &across.to_string()), ("down", &down.to_string())]);
        self.bytes(&self.files_path(at, &format!("/files/picture?{query}")), None).await
    }

    pub fn file_url(&self, at: &FilesAt, path: &str, download: bool, key: Option<&str>) -> String {
        let mut params = vec![("path", path)];
        if download {
            params.push(("download", "1"));
        }
        if let Some(key) = key {
            params.push(("key", key));
        }
        self.url(&format!(
            "/api{}",
            self.files_path(at, &format!("/files/content?{}", query(&params)))
        ))
    }

    pub fn archive_url(&self, at: &FilesAt, paths: &[String], key: Option<&str>) -> String {
        let mut params: Vec<(&str, &str)> = paths.iter().map(|p| ("path", p.as_str())).collect();
        if let Some(key) = key {
            params.push(("key", key));
        }
        self.url(&format!(
            "/api{}",
            self.files_path(at, &format!("/files/archive?{}", query(&params)))
        ))
    }
}
