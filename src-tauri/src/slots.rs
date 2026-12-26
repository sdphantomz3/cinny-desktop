use crate::vault;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const ADMIN_META_AAD: &[u8] = b"cinny-admin-meta-v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlotMeta {
    pub id: String,
    pub label: String,
    pub is_admin: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SlotIndex {
    #[serde(default)]
    pub slots: Vec<SlotMeta>,
}

pub struct SlotsStore {
    pub vaults_dir: PathBuf,
    pub meta_path: PathBuf,
}

impl SlotsStore {
    pub fn new(root: &Path) -> Self {
        Self {
            vaults_dir: root.join("vaults"),
            meta_path: root.join("meta.cinny"),
        }
    }

    pub fn load(&self, admin_key: &[u8; 32]) -> Result<SlotIndex, String> {
        let bytes = vault::decrypt_blob_from_file(&self.meta_path, admin_key, ADMIN_META_AAD)?;
        serde_json::from_slice::<SlotIndex>(&bytes)
            .map_err(|e| format!("Failed to parse vault metadata: {e}"))
    }

    pub fn save(&self, admin_key: &[u8; 32], index: &SlotIndex) -> Result<(), String> {
        if !self.vaults_dir.exists() {
            fs::create_dir_all(&self.vaults_dir)
                .map_err(|e| format!("Failed to create vault directory: {e}"))?;
        }
        let bytes = serde_json::to_vec(index)
            .map_err(|e| format!("Failed to serialize vault metadata: {e}"))?;
        vault::encrypt_blob_to_file(&self.meta_path, admin_key, ADMIN_META_AAD, &bytes)
    }

    pub fn vault_path(&self, id: &str) -> PathBuf {
        self.vaults_dir.join(format!("{id}.cinnyvault"))
    }

    pub fn list_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.vaults_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("cinnyvault") {
                    continue;
                }
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    ids.push(stem.to_string());
                }
            }
        }
        ids.sort();
        ids
    }

    pub fn new_id(&self) -> String {
        loop {
            let id = vault::generate_id();
            if !self.vault_path(&id).exists() {
                return id;
            }
        }
    }
}
