//! What apps add to a person's search. Apps add it ahead of time and never see what's typed.

use std::{
    collections::HashSet,
    sync::{Arc, atomic::Ordering},
};

use serde::Serialize;
use sqlx::{Sqlite, Transaction};

use super::{Asking, Index, LONGEST_KEY, LONGEST_QUERY, text};
use crate::error::{AppError, Result};

const MOST_ITEMS: i64 = 10_000;
const CANDIDATES: i64 = 100;
const LONGEST_LINE: usize = 200;
const LONGEST_TEXT: usize = 32 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub detail: Option<String>,
    pub text: Option<String>,
    pub route: String,
    /// Starts with `~/`.
    pub file: Option<String>,
    pub modified: i64,
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct Added {
    pub id: String,
    pub modified: i64,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct FoundItem {
    pub app: String,
    pub title: String,
    pub detail: Option<String>,
    pub route: String,
    #[serde(skip)]
    pub file: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    title: String,
    detail: Option<String>,
    text: Option<String>,
    route: String,
    file: Option<String>,
}

fn refused(reason: &str) -> AppError {
    AppError::Native(reason.to_owned())
}

fn short(text: &str) -> String {
    text.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).take(LONGEST_LINE).collect()
}

/// How many of the words typed are in `text`.
fn fits(text: &str, typed: &[String]) -> usize {
    let words = text::words(&text.to_lowercase());
    typed.iter().filter(|typed| words.iter().any(|word| word.starts_with(typed.as_str()))).count()
}

/// The first line of `text` with the most of what was typed, without the marks of a heading or list.
fn line(text: &str, typed: &[String]) -> Option<String> {
    let mut best = (0, "");
    for line in text.lines() {
        let fits = fits(line, typed);
        if fits > best.0 {
            best = (fits, line);
        }
    }
    (best.0 > 0).then(|| short(best.1.trim_start_matches(['#', '-', '*', '>', ' ', '\t'])))
}

async fn remove(tx: &mut Transaction<'_, Sqlite>, app: &str, item: &str) -> Result<bool> {
    let id: Option<i64> = sqlx::query_scalar("DELETE FROM items WHERE app = $1 AND item = $2 RETURNING id")
        .bind(app)
        .bind(item)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(id) = id {
        sqlx::query("DELETE FROM item_words WHERE rowid = $1").bind(id).execute(&mut **tx).await?;
    }
    Ok(id.is_some())
}

impl Index {
    /// Starts having apps catch up, unless that's happening already.
    pub fn ask_apps(self: &Arc<Self>) -> Option<Asking> {
        (!self.asking.swap(true, Ordering::AcqRel)).then(|| Asking(self.clone()))
    }

    pub fn asking(&self) -> bool {
        self.asking.load(Ordering::Acquire)
    }

    pub async fn app_on(&self, app: &str) -> Result<bool> {
        Ok(self.setting(&format!("app/{app}")).await?.as_deref() != Some("off"))
    }

    pub async fn set_app(&self, app: &str, on: bool) -> Result<()> {
        let _writing = self.writing.lock().await;
        self.set(&format!("app/{app}"), if on { "on" } else { "off" }).await?;
        if !on {
            self.clear_app(app).await?;
        }
        Ok(())
    }

    /// Empties what another version of an app added, which may open to places that are gone.
    pub async fn app_version(&self, app: &str, version: &str) -> Result<()> {
        let _writing = self.writing.lock().await;
        let name = format!("version/{app}");
        if self.setting(&name).await?.as_deref() != Some(version) {
            self.clear_app(app).await?;
            self.set(&name, version).await?;
        }
        Ok(())
    }

    pub(super) async fn forget_app(&self, app: &str) -> Result<()> {
        self.clear_app(app).await?;
        sqlx::query("DELETE FROM settings WHERE name IN ('app/' || $1, 'version/' || $1)")
            .bind(app)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM picks WHERE substr(key, 1, length($1)) = $1")
            .bind(format!("app/{app}#"))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn clear_app(&self, app: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM item_words WHERE rowid IN (SELECT id FROM items WHERE app = $1)")
            .bind(app)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM items WHERE app = $1").bind(app).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn added(&self, app: &str) -> Result<Vec<Added>> {
        let added = sqlx::query_as("SELECT item AS id, modified FROM items WHERE app = $1").bind(app);
        Ok(added.fetch_all(&self.pool).await?)
    }

    pub async fn add(&self, app: &str, items: Vec<Item>) -> Result<()> {
        for item in &items {
            if item.id.is_empty() || item.id.len() > LONGEST_KEY || item.title.trim().is_empty() {
                return Err(refused("an item needs an id and a title"));
            }
            if !item.route.starts_with('/') || format!("app/{app}#{}", item.route).len() > LONGEST_KEY {
                return Err(refused("an item's route must start with / and can't be too long"));
            }
        }
        let _writing = self.writing.lock().await;
        if !self.app_on(app).await? {
            return Err(refused("search is turned off for this app"));
        }
        let mut total: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM items WHERE app = $1").bind(app).fetch_one(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        for item in items {
            if !remove(&mut tx, app, &item.id).await? {
                total += 1;
            }
            if total > MOST_ITEMS {
                return Err(refused("an app can add up to 10,000 items"));
            }
            let title = short(&item.title);
            let text = item.text.as_deref().map(|text| &text[..text.floor_char_boundary(LONGEST_TEXT)]);
            let id = sqlx::query(
                "INSERT INTO items (app, item, title, detail, text, route, file, modified) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(app)
            .bind(&item.id)
            .bind(&title)
            .bind(item.detail.as_deref().map(short).filter(|detail| !detail.is_empty()))
            .bind(text)
            .bind(&item.route)
            .bind(item.file.filter(|file| file.len() <= LONGEST_KEY))
            .bind(item.modified)
            .execute(&mut *tx)
            .await?
            .last_insert_rowid();
            sqlx::query("INSERT INTO item_words (rowid, title, text) VALUES ($1, $2, $3)")
                .bind(id)
                .bind(text::all_words(&title))
                .bind(text.map(|text| text::words(text).join(" ")).unwrap_or_default())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn remove(&self, app: &str, items: &[String]) -> Result<()> {
        let _writing = self.writing.lock().await;
        let mut tx = self.pool.begin().await?;
        for item in items {
            remove(&mut tx, app, item).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// What an app added that fits `query`, by title before by text, and newest first within those.
    pub async fn find_items(&self, app: &str, query: &str, limit: usize) -> Result<Vec<FoundItem>> {
        let typed: String = query.trim().to_lowercase().chars().take(LONGEST_QUERY).collect();
        let words = text::words(&typed);
        if words.is_empty() || typed.len() < 2 || !self.app_on(app).await? {
            return Ok(Vec::new());
        }
        let all: Vec<String> = words.iter().map(|word| format!("\"{word}\"*")).collect();
        let all = all.join(" AND ");
        let mut rows: Vec<Row> = Vec::new();
        for matching in [format!("title : ({all})"), all] {
            let more: Vec<Row> = sqlx::query_as(
                "SELECT i.id, i.title, i.detail, i.text, i.route, i.file \
                 FROM item_words w JOIN items i ON i.id = w.rowid \
                 WHERE item_words MATCH $1 AND i.app = $2 ORDER BY i.modified DESC LIMIT $3",
            )
            .bind(matching)
            .bind(app)
            .bind(CANDIDATES)
            .fetch_all(&self.pool)
            .await?;
            rows.extend(more);
            if rows.len() >= limit {
                break;
            }
        }
        let mut seen = HashSet::new();
        rows.retain(|row| seen.insert(row.id));
        let in_title = |row: &Row| fits(&row.title, &words) == words.len();
        rows.sort_by_cached_key(|row| {
            std::cmp::Reverse(if in_title(row) { text::score(&row.title, &typed, &words) } else { 0 })
        });
        rows.truncate(limit);
        Ok(rows
            .into_iter()
            .map(|row| {
                let line = row.text.as_deref().filter(|_| !in_title(&row)).and_then(|text| line(text, &words));
                FoundItem {
                    app: app.to_owned(),
                    detail: line.or(row.detail),
                    title: row.title,
                    route: row.route,
                    file: row.file,
                }
            })
            .collect())
    }
}
