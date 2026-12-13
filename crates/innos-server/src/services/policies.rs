use crate::store::{Schedule};
use std::collections::BTreeMap;

use innos::{
    error::Result,
    store::Store,
};

use super::policy::Policy;

pub trait Policies {
    fn backup_schedule(&self) -> impl Future<Output = Result<Schedule>> + Send;
    fn saved_backup_policy(&self) -> impl Future<Output = Result<(Policy, bool)>> + Send;
    fn backup_policy(&self) -> impl Future<Output = Result<Policy>> + Send;
    fn set_backup_policy(&self, policy: &Policy) -> impl Future<Output = Result<()>> + Send;
    fn service_backup_policies(&self) -> impl Future<Output = Result<BTreeMap<String, Policy>>> + Send;
    fn set_service_backup_policy(
        &self,
        service: &str,
        policy: Option<&Policy>,
    ) -> impl Future<Output = Result<()>> + Send;
    fn set_backup_schedule(&self, schedule: Schedule) -> impl Future<Output = Result<()>> + Send;
}

impl Policies for Store {
    async fn backup_schedule(&self) -> Result<Schedule> {
        let (policy, chosen) = self.saved_backup_policy().await?;
        Ok(Schedule {
            enabled: policy.enabled,
            hour: policy.start,
            chosen,
        })
    }

    async fn saved_backup_policy(&self) -> Result<(Policy, bool)> {
        let saved: Option<(bool, i64, Option<String>)> =
            sqlx::query_as("SELECT enabled, hour, policy FROM backup_schedule")
                .fetch_optional(&self.pool())
                .await?;
        Ok(match saved {
            None => (Policy::default(), false),
            Some((_, _, Some(text))) => (
                serde_json::from_str::<Policy>(&text)
                    .ok()
                    .filter(Policy::valid)
                    .unwrap_or_default(),
                true,
            ),
            Some((enabled, hour, None)) => (
                Policy {
                    enabled,
                    start: hour.clamp(0, 23) as u8,
                    ..Policy::default()
                },
                true,
            ),
        })
    }

    async fn backup_policy(&self) -> Result<Policy> {
        Ok(self.saved_backup_policy().await?.0)
    }

    async fn set_backup_policy(&self, policy: &Policy) -> Result<()> {
        let text = serde_json::to_string(policy).map_err(innos::error::AppError::internal)?;
        sqlx::query(
            "INSERT INTO backup_schedule (id, enabled, hour, policy) VALUES (1, $1, $2, $3)
             ON CONFLICT (id) DO UPDATE SET enabled = $1, hour = $2, policy = $3",
        )
        .bind(policy.enabled)
        .bind(i64::from(policy.start.min(23)))
        .bind(text)
        .execute(&self.pool())
        .await?;
        self.touched("backup_schedule", "id", 1);
        Ok(())
    }

    async fn service_backup_policies(&self) -> Result<BTreeMap<String, Policy>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT service, policy FROM backup_service_policies")
                .fetch_all(&self.pool())
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(service, text)| {
                let policy = serde_json::from_str::<Policy>(&text).ok()?;
                policy.valid().then_some((service, policy))
            })
            .collect())
    }

    async fn set_service_backup_policy(&self, service: &str, policy: Option<&Policy>) -> Result<()> {
        match policy {
            Some(policy) => {
                let text =
                    serde_json::to_string(policy).map_err(innos::error::AppError::internal)?;
                sqlx::query(
                    "INSERT INTO backup_service_policies (service, policy) VALUES ($1, $2)
                     ON CONFLICT (service) DO UPDATE SET policy = $2",
                )
                .bind(service)
                .bind(text)
                .execute(&self.pool())
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM backup_service_policies WHERE service = $1")
                    .bind(service)
                    .execute(&self.pool())
                    .await?;
            }
        }
        self.touched("backup_service_policies", "service", service);
        Ok(())
    }

    async fn set_backup_schedule(&self, schedule: Schedule) -> Result<()> {
        let policy = Policy {
            enabled: schedule.enabled,
            start: schedule.hour.min(23),
            ..self.backup_policy().await?
        };
        self.set_backup_policy(&policy).await
    }
}
