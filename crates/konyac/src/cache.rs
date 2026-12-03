use crate::api::ThinkingLevel;
use crate::config::CacheConfig;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const MAX_CACHED_VALUE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub service: String,
    pub model: String,
    pub target_lang: String,
    pub thinking: Option<ThinkingLevel>,
    pub system_prompt: String,
    pub extra_prompt: Option<String>,
    pub json_schema: Option<String>,
    pub allow_untranslatable_sentinel: bool,
    pub text: String,
}

impl CacheKey {
    pub fn byte_len(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.service.len()
            + self.model.len()
            + self.target_lang.len()
            + self.system_prompt.len()
            + self.extra_prompt.as_ref().map_or(0, String::len)
            + self.json_schema.as_ref().map_or(0, String::len)
            + self.text.len()
    }
}

struct CacheEntry {
    value: std::sync::Arc<str>,
    inserted_at: Instant,
    last_used: u64,
    byte_size: usize,
}

struct CacheInner {
    entries: HashMap<CacheKey, CacheEntry>,
    used_bytes: usize,
    seq: u64,
}

pub struct TranslationCache {
    max_entries: usize,
    ttl: Duration,
    max_bytes: usize,
    inner: Mutex<CacheInner>,
}

impl TranslationCache {
    pub fn from_config(config: &CacheConfig) -> Option<Self> {
        if config.max_entries == 0 {
            return None;
        }
        Some(Self {
            max_entries: config.max_entries,
            ttl: Duration::from_secs(config.ttl_secs),
            max_bytes: config.max_bytes,
            inner: Mutex::new(CacheInner {
                entries: HashMap::new(),
                used_bytes: 0,
                seq: 0,
            }),
        })
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn get(&self, key: &CacheKey) -> Option<std::sync::Arc<str>> {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let expired = inner
            .entries
            .get(key)
            .is_some_and(|entry| now.saturating_duration_since(entry.inserted_at) >= self.ttl);
        if expired {
            if let Some(removed) = inner.entries.remove(key) {
                inner.used_bytes = inner.used_bytes.saturating_sub(removed.byte_size);
            }
            return None;
        }
        inner.seq = inner.seq.wrapping_add(1);
        let seq = inner.seq;
        let entry = inner.entries.get_mut(key)?;
        entry.last_used = seq;
        Some(std::sync::Arc::clone(&entry.value))
    }

    pub fn insert(&self, key: CacheKey, value: String) {
        if value.is_empty() || value.len() > MAX_CACHED_VALUE_BYTES {
            return;
        }
        let entry_bytes = key.byte_len().saturating_add(value.len());
        if entry_bytes > self.max_bytes {
            return;
        }

        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        let expired_keys: Vec<CacheKey> = inner
            .entries
            .iter()
            .filter(|&(_, v)| now.saturating_duration_since(v.inserted_at) >= self.ttl)
            .map(|(k, _)| k.clone())
            .collect();
        for expired_key in expired_keys {
            if let Some(removed) = inner.entries.remove(&expired_key) {
                inner.used_bytes = inner.used_bytes.saturating_sub(removed.byte_size);
            }
        }

        if let Some(existing) = inner.entries.remove(&key) {
            inner.used_bytes = inner.used_bytes.saturating_sub(existing.byte_size);
        }

        while inner.entries.len() >= self.max_entries
            || inner.used_bytes.saturating_add(entry_bytes) > self.max_bytes
        {
            let Some(oldest_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = inner.entries.remove(&oldest_key) {
                inner.used_bytes = inner.used_bytes.saturating_sub(removed.byte_size);
            }
        }

        inner.seq = inner.seq.wrapping_add(1);
        let seq = inner.seq;
        inner.used_bytes = inner.used_bytes.saturating_add(entry_bytes);
        inner.entries.insert(
            key,
            CacheEntry {
                value: std::sync::Arc::from(value),
                inserted_at: now,
                last_used: seq,
                byte_size: entry_bytes,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key(text: &str) -> CacheKey {
        CacheKey {
            service: "s".into(),
            model: "m".into(),
            target_lang: "zh-CN".into(),
            thinking: None,
            system_prompt: "sys".into(),
            extra_prompt: None,
            json_schema: None,
            allow_untranslatable_sentinel: false,
            text: text.into(),
        }
    }

    #[test]
    fn disabled_when_max_entries_is_zero() {
        assert!(TranslationCache::from_config(&CacheConfig::default()).is_none());
    }

    #[test]
    fn evicts_lru_and_enforces_byte_budget() {
        let cache = TranslationCache::from_config(&CacheConfig {
            max_entries: 2,
            ttl_secs: 60,
            max_bytes: 1024,
        })
        .unwrap();

        let k1 = sample_key("one");
        let k2 = sample_key("two");
        let k3 = sample_key("three");

        cache.insert(k1.clone(), "1".into());
        cache.insert(k2.clone(), "2".into());
        // Touch k1 so k2 becomes least recently used.
        assert_eq!(cache.get(&k1).as_deref(), Some("1"));
        cache.insert(k3.clone(), "3".into());

        assert_eq!(cache.get(&k1).as_deref(), Some("1"));
        assert!(cache.get(&k2).is_none());
        assert_eq!(cache.get(&k3).as_deref(), Some("3"));

        // Byte budget eviction: large entry forces remaining entries out if needed.
        let tiny_budget = TranslationCache::from_config(&CacheConfig {
            max_entries: 10,
            ttl_secs: 60,
            max_bytes: k1.byte_len() + 20,
        })
        .unwrap();
        tiny_budget.insert(k1.clone(), "1234567890".into());
        tiny_budget.insert(k2.clone(), "abcdefghij".into());
        assert!(tiny_budget.get(&k1).is_none());
        assert_eq!(tiny_budget.get(&k2).as_deref(), Some("abcdefghij"));
    }

    #[test]
    fn expires_entries_after_ttl_without_overflow() {
        let max_ttl = TranslationCache::from_config(&CacheConfig {
            max_entries: 4,
            ttl_secs: u64::MAX,
            max_bytes: 4096,
        })
        .unwrap();
        let key = sample_key("huge-ttl");
        max_ttl.insert(key.clone(), "ok".into());
        assert_eq!(max_ttl.get(&key).as_deref(), Some("ok"));

        let cache = TranslationCache {
            max_entries: 4,
            ttl: Duration::from_millis(20),
            max_bytes: 4096,
            inner: Mutex::new(CacheInner {
                entries: HashMap::new(),
                used_bytes: 0,
                seq: 0,
            }),
        };
        let key = sample_key("ephemeral");
        cache.insert(key.clone(), "短暂的".into());
        assert_eq!(cache.get(&key).as_deref(), Some("短暂的"));
        std::thread::sleep(Duration::from_millis(30));
        assert!(cache.get(&key).is_none());
    }
}
