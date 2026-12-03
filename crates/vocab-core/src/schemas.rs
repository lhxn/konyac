use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const SUPPORTED_VOCABD_API_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SchemaBundle {
    pub extract_vocab_v1: Value,
    pub vocab_card_v1: Value,
    pub extract_tip_v1: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SchemaManifest {
    pub api_version: u32,
    pub manifest_etag: String,
    pub schemas: SchemaBundle,
}

/// Computes canonical deterministic SHA-256 ETag (`"v1-<16 hex>"`) over `api_version`
/// and the sorted-key JSON serialization of the bundled `v1` schemas.
pub fn compute_manifest_etag(api_version: u32, schemas: &SchemaBundle) -> String {
    let payload = canonical_value(&json!({
        "api_version": api_version,
        "schemas": schemas,
    }));
    let bytes = serde_json::to_vec(&payload).expect("canonical schema JSON always serializes");
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    format!("v1-{hex}")
}

fn canonical_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), canonical_value(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

pub fn authoritative_schema_manifest() -> SchemaManifest {
    authoritative_manifest().clone()
}

pub fn authoritative_manifest_etag() -> &'static str {
    &authoritative_manifest().manifest_etag
}

pub fn authoritative_manifest() -> &'static SchemaManifest {
    static MANIFEST: std::sync::OnceLock<SchemaManifest> = std::sync::OnceLock::new();
    MANIFEST.get_or_init(|| {
        let schemas = SchemaBundle {
            extract_vocab_v1: bundled_extract_vocab_v1(),
            vocab_card_v1: bundled_vocab_card_v1(),
            extract_tip_v1: bundled_extract_tip_v1(),
        };
        let manifest_etag = compute_manifest_etag(SUPPORTED_VOCABD_API_VERSION, &schemas);
        SchemaManifest {
            api_version: SUPPORTED_VOCABD_API_VERSION,
            manifest_etag,
            schemas,
        }
    })
}

pub fn bundled_extract_vocab_v1() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["vocab"],
        "properties": {
            "vocab": {
                "type": "array",
                "description": "0 to 3 high-value unfamiliar words, phrasal verbs, idioms, or collocations in the source text that are not already covered by the skip list. Return [] if none.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["lemma", "gloss"],
                    "properties": {
                        "lemma": {
                            "type": "string",
                            "description": "Canonical dictionary form (e.g. 'turn down', 'put up with')."
                        },
                        "gloss": {
                            "type": "string",
                            "description": "Concise contextual meaning in the target language."
                        }
                    }
                }
            }
        }
    })
}

pub fn bundled_vocab_card_v1() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "lemma",
            "kind",
            "phonetic",
            "pos",
            "gloss",
            "definition",
            "usage_note",
            "collocations",
            "examples",
            "forms"
        ],
        "properties": {
            "lemma": {
                "type": "string",
                "description": "Canonical dictionary form."
            },
            "kind": {
                "type": "string",
                "enum": ["word", "phrasal_verb", "idiom", "collocation", "term"]
            },
            "phonetic": {
                "type": "string",
                "description": "Standard IPA pronunciation if certain, otherwise empty string."
            },
            "pos": {
                "type": "string",
                "description": "Part of speech in context (e.g. 'v.', 'n.', 'phr. v.', 'idiom')."
            },
            "gloss": {
                "type": "string",
                "description": "Short contextual meaning for card list and skip-list hints."
            },
            "definition": {
                "type": "string",
                "description": "Concise contextual explanation in 1 to 2 sentences."
            },
            "usage_note": {
                "type": "string",
                "description": "Register, grammar pattern, or nuance tip; empty string if unnecessary."
            },
            "collocations": {
                "type": "array",
                "items": {
                    "type": "string"
                },
                "description": "2 to 4 natural collocations."
            },
            "examples": {
                "type": "array",
                "description": "1 to 2 short bilingual example sentences matching this sense.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source", "translation"],
                    "properties": {
                        "source": {
                            "type": "string"
                        },
                        "translation": {
                            "type": "string"
                        }
                    }
                }
            },
            "forms": {
                "type": "array",
                "items": {
                    "type": "string"
                },
                "description": "Key inflections or spelling variants for local matching."
            }
        }
    })
}

pub fn bundled_extract_tip_v1() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["target_lemma", "kind", "title", "content"],
        "properties": {
            "target_lemma": {
                "type": "string",
                "description": "Suggested canonical word or phrase this tip belongs to, or empty string if unclear."
            },
            "kind": {
                "type": "string",
                "enum": ["mnemonic", "etymology", "contrast", "usage", "note"]
            },
            "title": {
                "type": "string",
                "description": "Short descriptive title (e.g. 'Word root: ubique' or 'vs prohibit')."
            },
            "content": {
                "type": "string",
                "description": "Distilled, concise tip content in Markdown without conversational filler."
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_manifest_matches_docs_fixture_and_etag_is_deterministic() {
        let doc = include_str!("../../../docs/VOCABD_SPEC.md");
        let marker = doc.find("\"extract_vocab_v1\"").unwrap();
        let fence_start = doc[..marker].rfind("```json\n").unwrap() + "```json\n".len();
        let fence_end = doc[fence_start..].find("\n```").unwrap() + fence_start;
        let spec_manifest: Value = serde_json::from_str(&doc[fence_start..fence_end]).unwrap();

        let manifest = authoritative_schema_manifest();
        assert_eq!(manifest.api_version, 1);
        assert_eq!(
            manifest.schemas.extract_vocab_v1,
            spec_manifest["schemas"]["extract_vocab_v1"]
        );
        assert_eq!(
            manifest.schemas.vocab_card_v1,
            spec_manifest["schemas"]["vocab_card_v1"]
        );
        assert_eq!(
            manifest.schemas.extract_tip_v1,
            spec_manifest["schemas"]["extract_tip_v1"]
        );
        assert!(manifest.manifest_etag.starts_with("v1-"));
        assert_eq!(manifest.manifest_etag.len(), 19);
        assert_eq!(
            manifest.manifest_etag,
            authoritative_schema_manifest().manifest_etag
        );
    }
}
