//! Redis-backed hot store implementation for paging and deduplication.
//! Uses Redis lists for event rings and TTL keys for dedup markers.

use std::time::Duration;

use async_trait::async_trait;
use redis::{aio::ConnectionManager, AsyncCommands};

use crate::domain::SmsEvent;

use super::{HotStore, HotStoreWriteError};

/// Redis-backed hot store with simple list-based ring buffer per org (single org for now).
pub struct RedisHotStore {
    client: ConnectionManager,
    list_key: String,
    dedup_prefix: String,
    capacity: usize,
}

impl RedisHotStore {
    pub async fn new(url: &str, capacity: usize) -> Result<Self, String> {
        let client = redis::Client::open(url)
            .map_err(|err| format!("failed to open redis client: {}", err))?;
        let manager = ConnectionManager::new(client)
            .await
            .map_err(|err| format!("failed to connect redis: {}", err))?;
        Ok(Self {
            client: manager,
            list_key: "syncserver:events".into(),
            dedup_prefix: "syncserver:dedup:".into(),
            capacity,
        })
    }

    fn dedup_key(&self, key: &str) -> String {
        format!("{}{}", self.dedup_prefix, key)
    }
}

#[async_trait]
impl HotStore for RedisHotStore {
    async fn append_event(&self, event: SmsEvent) {
        let _ = self.try_append_event(event).await;
    }

    async fn try_append_event(&self, event: SmsEvent) -> Result<(), HotStoreWriteError> {
        let payload = serde_json::to_string(&event).map_err(|_| HotStoreWriteError)?;
        let last = isize::try_from(self.capacity)
            .ok()
            .and_then(|capacity| capacity.checked_sub(1))
            .filter(|last| *last >= 0)
            .ok_or(HotStoreWriteError)?;
        let mut conn = self.client.clone();
        redis::pipe()
            .atomic()
            .cmd("LPUSH")
            .arg(&self.list_key)
            .arg(payload)
            .ignore()
            .cmd("LTRIM")
            .arg(&self.list_key)
            .arg(0)
            .arg(last)
            .ignore()
            .query_async::<()>(&mut conn)
            .await
            .map_err(|_| HotStoreWriteError)
    }

    async fn update_event(&self, event: SmsEvent) -> Option<SmsEvent> {
        // Find the prior encoded value, then atomically compare and replace
        // just that row. Appends may move it but cannot be lost to a rewrite.
        const REPLACE_ROW: &str = r#"
            local rows = redis.call('LRANGE', KEYS[1], 0, ARGV[3])
            for i, row in ipairs(rows) do
                if row == ARGV[1] then
                    redis.call('LSET', KEYS[1], i - 1, ARGV[2])
                    return 1
                end
            end
            return 0
        "#;
        let last = isize::try_from(self.capacity).ok()?.checked_sub(1)?;
        if last < 0 {
            return None;
        }
        let replacement = serde_json::to_string(&event).ok()?;
        let mut conn = self.client.clone();
        for _ in 0..3 {
            let entries: Vec<String> = conn.lrange(&self.list_key, 0, last).await.ok()?;
            let previous = entries.into_iter().find(|raw| {
                serde_json::from_str::<SmsEvent>(raw).is_ok_and(|stored| stored.id == event.id)
            })?;
            let applied: i64 = redis::cmd("EVAL")
                .arg(REPLACE_ROW)
                .arg(1)
                .arg(&self.list_key)
                .arg(previous)
                .arg(&replacement)
                .arg(last)
                .query_async(&mut conn)
                .await
                .ok()?;
            if applied == 1 {
                return Some(event);
            }
        }
        None
    }

    async fn get_event(&self, id: &str) -> Option<SmsEvent> {
        let entries = self.latest(self.capacity).await;
        entries.into_iter().find(|e| e.id == id)
    }

    async fn latest(&self, limit: usize) -> Vec<SmsEvent> {
        let mut conn = self.client.clone();
        let values: Vec<String> = conn
            .lrange(&self.list_key, 0, (limit as isize) - 1)
            .await
            .unwrap_or_default();
        values
            .into_iter()
            .filter_map(|v| serde_json::from_str(&v).ok())
            .collect()
    }

    async fn page_before(&self, anchor_id: &str, limit: usize) -> Vec<SmsEvent> {
        let entries = self.latest(self.capacity).await;
        let mut collected = Vec::new();
        let mut found = false;
        for event in entries.iter() {
            if found && collected.len() < limit {
                collected.push(event.clone());
            }
            if event.id == anchor_id {
                found = true;
            }
            if collected.len() == limit {
                break;
            }
        }
        collected
    }

    async fn page_after(&self, anchor_id: &str, limit: usize) -> Vec<SmsEvent> {
        let entries = self.latest(self.capacity).await;
        let mut collected = Vec::new();
        let mut found = false;
        for event in entries.iter().rev() {
            if found && collected.len() < limit {
                collected.push(event.clone());
            }
            if event.id == anchor_id {
                found = true;
            }
            if collected.len() == limit {
                break;
            }
        }
        collected.reverse();
        collected
    }

    async fn set_dedup_key(&self, key: &str, ttl: Duration) {
        let mut conn = self.client.clone();
        let _: () = conn
            .set_ex(self.dedup_key(key), "1", ttl.as_secs())
            .await
            .unwrap_or_default();
    }

    async fn has_dedup_key(&self, key: &str) -> bool {
        let mut conn = self.client.clone();
        conn.exists(self.dedup_key(key)).await.unwrap_or(false)
    }
}
