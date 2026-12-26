use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Duration;
use zeroize::Zeroizing;

const VAULT_MAGIC: &[u8; 8] = b"CNYVLT01";
const CHUNK_SIZE: usize = 1024 * 1024;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = 8 + 4 + 4 + 4 + SALT_LEN;

const DEFAULT_M_COST: u32 = 65536; // 64 MiB
const DEFAULT_T_COST: u32 = 3;
const DEFAULT_P_COST: u32 = 2;

pub const VAULT_FILE_NAME: &str = "vault.cinnyvault";
pub const PROFILE_DIR_NAME: &str = "profile";
pub const LOCK_PROFILE_DIR_NAME: &str = "lock-profile";

pub fn generate_id() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut id = String::with_capacity(16);
    for b in bytes {
        id.push_str(&format!("{b:02x}"));
    }
    id
}

#[derive(Clone, Copy, Debug)]
pub struct KdfParams {
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self {
            m_cost: DEFAULT_M_COST,
            t_cost: DEFAULT_T_COST,
            p_cost: DEFAULT_P_COST,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VaultHeader {
    pub params: KdfParams,
    pub salt: [u8; SALT_LEN],
}

impl VaultHeader {
    fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..8].copy_from_slice(VAULT_MAGIC);
        out[8..12].copy_from_slice(&self.params.m_cost.to_le_bytes());
        out[12..16].copy_from_slice(&self.params.t_cost.to_le_bytes());
        out[16..20].copy_from_slice(&self.params.p_cost.to_le_bytes());
        out[20..36].copy_from_slice(&self.salt);
        out
    }

    fn read_from<R: Read>(reader: &mut R) -> Result<Self, String> {
        let mut buf = [0u8; HEADER_LEN];
        reader
            .read_exact(&mut buf)
            .map_err(|_| "Vault file is corrupted or incomplete.".to_string())?;
        if &buf[0..8] != VAULT_MAGIC {
            return Err("Unrecognized vault format.".to_string());
        }
        let m_cost = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        let t_cost = u32::from_le_bytes(buf[12..16].try_into().unwrap());
        let p_cost = u32::from_le_bytes(buf[16..20].try_into().unwrap());
        if !(8..=1024 * 1024).contains(&m_cost)
            || !(1..=32).contains(&t_cost)
            || !(1..=32).contains(&p_cost)
        {
            return Err("Vault file has invalid KDF parameters.".to_string());
        }
        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&buf[20..36]);
        Ok(Self {
            params: KdfParams {
                m_cost,
                t_cost,
                p_cost,
            },
            salt,
        })
    }
}

pub fn derive_key(
    passphrase: &str,
    params: KdfParams,
    salt: &[u8; SALT_LEN],
) -> Result<Zeroizing<[u8; 32]>, String> {
    let argon2 = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(params.m_cost, params.t_cost, params.p_cost, Some(32))
            .map_err(|e| format!("Invalid KDF parameters: {e}"))?,
    );
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase.as_bytes(), salt, &mut *key)
        .map_err(|e| format!("Failed to derive vault key: {e}"))?;
    Ok(key)
}

struct EncryptedWriter<W: Write> {
    inner: W,
    cipher: Aes256Gcm,
    aad_base: Vec<u8>,
    buf: Vec<u8>,
    chunk_index: u64,
}

impl<W: Write> EncryptedWriter<W> {
    fn new(inner: W, key: &[u8; 32], aad_base: Vec<u8>) -> Result<Self, String> {
        let cipher = Aes256Gcm::new_from_slice(key)
            .map_err(|_| "Failed to initialize encryption.".to_string())?;
        Ok(Self {
            inner,
            cipher,
            aad_base,
            buf: Vec::with_capacity(CHUNK_SIZE),
            chunk_index: 0,
        })
    }

    fn write_chunk(&mut self, data: &[u8]) -> io::Result<()> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);

        let mut aad = Vec::with_capacity(self.aad_base.len() + 8);
        aad.extend_from_slice(&self.aad_base);
        aad.extend_from_slice(&self.chunk_index.to_be_bytes());

        let ciphertext = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: data,
                    aad: &aad,
                },
            )
            .map_err(|_| io::Error::new(ErrorKind::Other, "vault encryption failed"))?;

        self.inner
            .write_all(&(ciphertext.len() as u32).to_le_bytes())?;
        self.inner.write_all(&nonce_bytes)?;
        self.inner.write_all(&ciphertext)?;
        self.chunk_index += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<W> {
        if !self.buf.is_empty() || self.chunk_index == 0 {
            let chunk = std::mem::take(&mut self.buf);
            self.write_chunk(&chunk)?;
            self.buf = chunk;
            self.buf.clear();
        }
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: Write> Write for EncryptedWriter<W> {
    fn write(&mut self, mut data: &[u8]) -> io::Result<usize> {
        let total = data.len();
        while !data.is_empty() {
            let space = CHUNK_SIZE - self.buf.len();
            let take = space.min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == CHUNK_SIZE {
                let chunk = std::mem::take(&mut self.buf);
                let result = self.write_chunk(&chunk);
                self.buf = chunk;
                self.buf.clear();
                result?;
            }
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct DecryptedReader<R: Read> {
    inner: R,
    cipher: Aes256Gcm,
    aad_base: Vec<u8>,
    chunk_index: u64,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: Read> DecryptedReader<R> {
    fn new(inner: R, key: &[u8; 32], aad_base: Vec<u8>) -> Result<Self, String> {
        let cipher = Aes256Gcm::new_from_slice(key)
            .map_err(|_| "Failed to initialize decryption.".to_string())?;
        Ok(Self {
            inner,
            cipher,
            aad_base,
            chunk_index: 0,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        })
    }

    fn read_next_chunk(&mut self) -> io::Result<()> {
        let mut len_buf = [0u8; 4];
        let mut read = 0usize;
        while read < 4 {
            let n = self.inner.read(&mut len_buf[read..])?;
            if n == 0 {
                if read == 0 {
                    self.eof = true;
                    return Ok(());
                }
                return Err(io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "corrupt vault (truncated chunk header)",
                ));
            }
            read += n;
        }
        let ciphertext_len = u32::from_le_bytes(len_buf) as usize;
        if ciphertext_len < TAG_LEN || ciphertext_len > CHUNK_SIZE + TAG_LEN + 64 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "corrupt vault (invalid chunk size)",
            ));
        }

        let mut nonce_bytes = [0u8; NONCE_LEN];
        self.inner.read_exact(&mut nonce_bytes)?;
        let mut ciphertext = vec![0u8; ciphertext_len];
        self.inner.read_exact(&mut ciphertext)?;

        let mut aad = Vec::with_capacity(self.aad_base.len() + 8);
        aad.extend_from_slice(&self.aad_base);
        aad.extend_from_slice(&self.chunk_index.to_be_bytes());

        let plaintext = self
            .cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    "Incorrect passphrase or corrupted vault.",
                )
            })?;

        self.buf = plaintext;
        self.pos = 0;
        self.chunk_index += 1;
        Ok(())
    }
}

impl<R: Read> Read for DecryptedReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.buf.len() {
                let n = out.len().min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            if self.eof {
                return Ok(0);
            }
            self.read_next_chunk()?;
            if self.eof {
                return Ok(0);
            }
            if self.buf.is_empty() {
                // Empty chunk (possible for an empty archive); continue.
                continue;
            }
        }
    }
}

struct ArchiveEntry {
    rel: String,
    abs: PathBuf,
    is_dir: bool,
    len: u64,
}

fn path_to_archive_name(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or_else(|| "Profile contains a non-UTF-8 file name.".to_string())?,
            ),
            _ => return Err("Profile contains an unsupported path component.".to_string()),
        }
    }
    Ok(parts.join("/"))
}

fn is_persistent_file(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    if lower == "ebwebview/local state" {
        return true;
    }
    const KEEP_ROOTS: &[&str] = &[
        "ebwebview/default/local storage",
        "ebwebview/default/indexeddb",
        "ebwebview/default/webstorage",
        "ebwebview/default/session storage",
    ];
    if KEEP_ROOTS
        .iter()
        .any(|root| lower.starts_with(root) && lower.as_bytes().get(root.len()) == Some(&b'/'))
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("ebwebview/default/network/") {
        if rest == "cookies" || rest.starts_with("cookies-") || rest.starts_with("cookies.") {
            return true;
        }
    }
    false
}

fn is_persistent_dir(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    if lower == "ebwebview" || lower == "ebwebview/default" || lower == "ebwebview/default/network" {
        return true;
    }
    const KEEP_ROOTS: &[&str] = &[
        "ebwebview/default/local storage",
        "ebwebview/default/indexeddb",
        "ebwebview/default/webstorage",
        "ebwebview/default/session storage",
    ];
    KEEP_ROOTS.iter().any(|root| {
        lower == *root
            || (lower.starts_with(root) && lower.as_bytes().get(root.len()) == Some(&b'/'))
    })
}

fn collect_entries(
    root: &Path,
    dir: &Path,
    out: &mut Vec<ArchiveEntry>,
) -> Result<(), String> {
    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("Failed to read profile directory: {e}"))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    children.sort();

    for path in children {
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Failed to inspect profile entry: {e}")),
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel_path = path
            .strip_prefix(root)
            .map_err(|_| "Failed to compute relative profile path.".to_string())?;
        let rel = path_to_archive_name(rel_path)?;
        if meta.is_dir() {
            if !is_persistent_dir(&rel) {
                continue;
            }
            out.push(ArchiveEntry {
                rel,
                abs: path.clone(),
                is_dir: true,
                len: 0,
            });
            collect_entries(root, &path, out)?;
        } else if meta.is_file() && is_persistent_file(&rel) {
            out.push(ArchiveEntry {
                rel,
                abs: path,
                is_dir: false,
                len: meta.len(),
            });
        }
    }
    Ok(())
}

fn write_archive_with_key<W: Write>(
    profile: &Path,
    out: W,
    key: &[u8; 32],
    aad_base: Vec<u8>,
) -> Result<W, String> {
    let mut entries = Vec::new();
    if profile.exists() {
        collect_entries(profile, profile, &mut entries)?;
    }
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));

    let mut writer = EncryptedWriter::new(out, key, aad_base)?;
    for entry in entries {
        let name_bytes = entry.rel.as_bytes();
        if name_bytes.is_empty() || entry.rel.len() > 32 * 1024 {
            return Err("Invalid profile entry name.".to_string());
        }
        let kind: u8 = if entry.is_dir { 0 } else { 1 };
        writer
            .write_all(&[kind])
            .and_then(|_| writer.write_all(&(name_bytes.len() as u32).to_le_bytes()))
            .and_then(|_| writer.write_all(&entry.len.to_le_bytes()))
            .and_then(|_| writer.write_all(name_bytes))
            .map_err(|e| format!("Failed to write vault: {e}"))?;

        if !entry.is_dir {
            let mut file = File::open(&entry.abs)
                .map_err(|e| format!("Failed to read profile file: {e}"))?;
            let copied = io::copy(&mut file, &mut writer)
                .map_err(|e| format!("Failed to archive profile file: {e}"))?;
            if copied != entry.len {
                return Err("Profile file changed while locking; retrying.".to_string());
            }
        }
    }

    let inner = writer
        .finish()
        .map_err(|e| format!("Failed to finalize vault: {e}"))?;
    Ok(inner)
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0usize;
    while read < buf.len() {
        let n = reader.read(&mut buf[read..])?;
        if n == 0 {
            if read == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "corrupt vault archive",
            ));
        }
        read += n;
    }
    Ok(true)
}

fn validate_archive_path(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() {
        return Err("Vault archive contains an empty path.".to_string());
    }
    let path = Path::new(name);
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if part.is_empty() {
                    return Err("Vault archive contains an invalid path.".to_string());
                }
                out.push(part);
            }
            _ => return Err("Vault archive contains an unsafe path.".to_string()),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("Vault archive contains an empty path.".to_string());
    }
    Ok(out)
}

fn extract_archive<R: Read>(profile: &Path, mut reader: R) -> Result<(), String> {
    fs::create_dir_all(profile).map_err(|e| format!("Failed to create profile directory: {e}"))?;

    loop {
        let mut header = [0u8; 13];
        let has_header = read_exact_or_eof(&mut reader, &mut header)
            .map_err(|e| format!("Failed to read vault archive: {e}"))?;
        if !has_header {
            break;
        }
        let kind = header[0];
        let name_len = u32::from_le_bytes(header[1..5].try_into().unwrap()) as usize;
        let data_len = u64::from_le_bytes(header[5..13].try_into().unwrap());
        if name_len == 0 || name_len > 32 * 1024 {
            return Err("Vault archive is corrupted.".to_string());
        }
        let mut name_buf = vec![0u8; name_len];
        reader
            .read_exact(&mut name_buf)
            .map_err(|e| format!("Failed to read vault archive: {e}"))?;
        let name = std::str::from_utf8(&name_buf)
            .map_err(|_| "Vault archive contains an invalid path.".to_string())?;
        let rel = validate_archive_path(name)?;
        let dest = profile.join(rel);

        match kind {
            0 => {
                if data_len != 0 {
                    return Err("Vault archive is corrupted.".to_string());
                }
                fs::create_dir_all(&dest)
                    .map_err(|e| format!("Failed to restore profile directory: {e}"))?;
            }
            1 => {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed to restore profile directory: {e}"))?;
                }
                let mut file = File::create(&dest)
                    .map_err(|e| format!("Failed to restore profile file: {e}"))?;
                let copied = {
                    let mut limited = (&mut reader).take(data_len);
                    io::copy(&mut limited, &mut file)
                        .map_err(|e| format!("Failed to restore profile file: {e}"))?
                };
                if copied != data_len {
                    return Err("Vault archive is corrupted.".to_string());
                }
            }
            _ => return Err("Vault archive is corrupted.".to_string()),
        }
    }
    Ok(())
}

pub fn encrypt_profile_to_file(
    profile: &Path,
    vault_path: &Path,
    key: &[u8; 32],
    header: &VaultHeader,
) -> Result<(), String> {
    let tmp_path = vault_path.with_extension("tmp");
    if tmp_path.exists() {
        let _ = fs::remove_file(&tmp_path);
    }
    let file = File::create(&tmp_path)
        .map_err(|e| format!("Failed to create vault file: {e}"))?;
    let mut writer = BufWriter::new(file);
    writer
        .write_all(&header.encode())
        .map_err(|e| format!("Failed to write vault header: {e}"))?;
    let writer = write_archive_with_key(profile, writer, key, header.encode().to_vec())?;
    let file = writer
        .into_inner()
        .map_err(|e| format!("Failed to flush vault: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("Failed to sync vault: {e}"))?;
    drop(file);
    fs::rename(&tmp_path, vault_path)
        .map_err(|e| format!("Failed to replace vault file: {e}"))?;
    Ok(())
}

pub fn read_header(vault_path: &Path) -> Result<VaultHeader, String> {
    let mut file = File::open(vault_path)
        .map_err(|e| format!("Failed to open vault file: {e}"))?;
    VaultHeader::read_from(&mut file)
}

pub fn encrypt_blob_to_file(
    path: &Path,
    key: &[u8; 32],
    aad: &[u8],
    data: &[u8],
) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    let file = File::create(&tmp).map_err(|e| format!("Failed to create metadata file: {e}"))?;
    let writer = BufWriter::new(file);
    let mut encrypted = EncryptedWriter::new(writer, key, aad.to_vec())?;
    encrypted
        .write_all(data)
        .map_err(|e| format!("Failed to encrypt metadata: {e}"))?;
    let writer = encrypted
        .finish()
        .map_err(|e| format!("Failed to finalize metadata: {e}"))?;
    let file = writer
        .into_inner()
        .map_err(|e| format!("Failed to flush metadata: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("Failed to sync metadata: {e}"))?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| format!("Failed to replace metadata file: {e}"))?;
    Ok(())
}

pub fn decrypt_blob_from_file(
    path: &Path,
    key: &[u8; 32],
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open metadata file: {e}"))?;
    let mut reader = DecryptedReader::new(file, key, aad.to_vec())?;
    let mut out = Vec::new();
    reader
        .read_to_end(&mut out)
        .map_err(|_| "Incorrect key or corrupted metadata.".to_string())?;
    Ok(out)
}

pub fn derive_for_vault(
    vault_path: &Path,
    passphrase: &str,
) -> Result<(Zeroizing<[u8; 32]>, VaultHeader), String> {
    let header = read_header(vault_path)?;
    let key = derive_key(passphrase, header.params, &header.salt)?;
    Ok((key, header))
}

pub fn verify_key(vault_path: &Path, key: &[u8; 32]) -> Result<bool, String> {
    let mut file = File::open(vault_path)
        .map_err(|e| format!("Failed to open vault file: {e}"))?;
    let header = VaultHeader::read_from(&mut file)?;
    let mut reader = DecryptedReader::new(file, key, header.encode().to_vec())?;
    let mut probe = [0u8; 1];
    match reader.read(&mut probe) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::InvalidData => Ok(false),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(format!("Failed to verify vault: {e}")),
    }
}

pub fn decrypt_vault_with_key(
    vault_path: &Path,
    profile: &Path,
    key: &[u8; 32],
) -> Result<VaultHeader, String> {
    let mut file = File::open(vault_path)
        .map_err(|e| format!("Failed to open vault file: {e}"))?;
    let header = VaultHeader::read_from(&mut file)?;
    let reader = DecryptedReader::new(file, key, header.encode().to_vec())?;

    if profile.exists() {
        wipe_dir_with_retry(profile, 10)?;
    }
    let result = extract_archive(profile, reader);
    match result {
        Ok(()) => Ok(header),
        Err(e) => {
            let _ = wipe_dir_with_retry(profile, 10);
            Err(e)
        }
    }
}

#[cfg(test)]
pub fn decrypt_vault_to_profile(
    vault_path: &Path,
    profile: &Path,
    passphrase: &str,
) -> Result<(Zeroizing<[u8; 32]>, VaultHeader), String> {
    let (key, header) = derive_for_vault(vault_path, passphrase)?;
    let decrypt_result = {
        let mut file = File::open(vault_path)
            .map_err(|e| format!("Failed to open vault file: {e}"))?;
        let file_header = VaultHeader::read_from(&mut file)?;
        let reader = DecryptedReader::new(file, &key, file_header.encode().to_vec())?;
        if profile.exists() {
            wipe_dir_with_retry(profile, 10)?;
        }
        let result = extract_archive(profile, reader);
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = wipe_dir_with_retry(profile, 10);
                Err(e)
            }
        }
    };
    decrypt_result?;
    Ok((key, header))
}

pub fn create_new_vault(
    profile: &Path,
    vault_path: &Path,
    passphrase: &str,
) -> Result<(Zeroizing<[u8; 32]>, VaultHeader), String> {
    if let Some(parent) = vault_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create vault directory: {e}"))?;
    }
    let mut salt = [0u8; SALT_LEN];
    rand::thread_rng().fill_bytes(&mut salt);
    let header = VaultHeader {
        params: KdfParams::default(),
        salt,
    };
    let key = derive_key(passphrase, header.params, &header.salt)?;
    encrypt_profile_to_file(profile, vault_path, &key, &header)?;
    Ok((key, header))
}

#[cfg(test)]
pub fn setup_new_vault(
    root: &Path,
    profile: &Path,
    vault_path: &Path,
    passphrase: &str,
) -> Result<(Zeroizing<[u8; 32]>, VaultHeader), String> {
    if vault_path.exists() {
        return Err("Vault is already initialized.".to_string());
    }
    fs::create_dir_all(profile)
        .map_err(|e| format!("Failed to create profile directory: {e}"))?;
    migrate_legacy_profile(root, profile)?;
    create_new_vault(profile, vault_path, passphrase)
}

pub fn rekey_vault_with_key(
    vault_path: &Path,
    old_key: &[u8; 32],
    new_passphrase: &str,
) -> Result<(Zeroizing<[u8; 32]>, VaultHeader), String> {
    let parent = vault_path
        .parent()
        .ok_or_else(|| "Invalid vault path.".to_string())?;
    let temp_profile = parent.join(format!("rekey-profile-{}", generate_id()));
    fs::create_dir_all(&temp_profile)
        .map_err(|e| format!("Failed to create temporary profile: {e}"))?;
    let result = (|| -> Result<(Zeroizing<[u8; 32]>, VaultHeader), String> {
        decrypt_vault_with_key(vault_path, &temp_profile, old_key)?;
        let temp_vault = parent.join(format!("rekey-{}.vault", generate_id()));
        let created = create_new_vault(&temp_profile, &temp_vault, new_passphrase)?;
        fs::rename(&temp_vault, vault_path)
            .map_err(|e| format!("Failed to replace vault: {e}"))?;
        Ok(created)
    })();
    let _ = wipe_dir_with_retry(&temp_profile, 20);
    result
}

pub fn rekey_vault(
    vault_path: &Path,
    old_passphrase: &str,
    new_passphrase: &str,
) -> Result<(), String> {
    let (key, _) = derive_for_vault(vault_path, old_passphrase)?;
    if !verify_key(vault_path, &key)? {
        return Err("Current passphrase is incorrect.".to_string());
    }
    rekey_vault_with_key(vault_path, &key, new_passphrase).map(|_| ())
}

pub fn wipe_file(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Failed to inspect file: {e}"))?;
    if meta.is_file() {
        overwrite_and_remove_file(path, &meta)
            .map_err(|e| format!("Failed to remove file: {e}"))?;
    } else {
        fs::remove_file(path).map_err(|e| format!("Failed to remove file: {e}"))?;
    }
    Ok(())
}

pub(crate) fn migrate_legacy_profile(root: &Path, profile: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            PROFILE_DIR_NAME
                | LOCK_PROFILE_DIR_NAME
                | VAULT_FILE_NAME
                | "vault.tmp"
                | "slots.json"
                | "slots.json.tmp"
                | "vaults"
        ) || name_str.starts_with("lock-profile")
        {
            continue;
        }
        let src = entry.path();
        let dest = profile.join(&name);
        if dest.exists() {
            continue;
        }
        fs::rename(&src, &dest).map_err(|e| {
            format!(
                "Failed to migrate previous Cinny data into the encrypted vault: {e}"
            )
        })?;
    }
    Ok(())
}

fn overwrite_and_remove_file(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    let mut perms = meta.permissions();
    perms.set_readonly(false);
    let _ = fs::set_permissions(path, perms);

    if meta.is_file() {
        if let Ok(mut file) = OpenOptions::new().write(true).open(path) {
            let zeros = [0u8; 64 * 1024];
            let mut remaining = meta.len();
            while remaining > 0 {
                let n = remaining.min(zeros.len() as u64) as usize;
                if file.write_all(&zeros[..n]).is_err() {
                    break;
                }
                remaining -= n as u64;
            }
            let _ = file.flush();
        }
    }
    fs::remove_file(path)
}

fn wipe_entry(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        fs::remove_file(path)?;
        return Ok(());
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            wipe_entry(&entry?.path())?;
        }
        let mut perms = meta.permissions();
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
        fs::remove_dir(path)
    } else {
        overwrite_and_remove_file(path, &meta)
    }
}

pub fn wipe_dir_with_retry(dir: &Path, attempts: usize) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    let mut last_err = None;
    for attempt in 0..attempts {
        match wipe_entry(dir) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < attempts {
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }
    Err(format!(
        "Failed to securely remove plaintext profile: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

pub fn lock_profile_with_retry(
    profile: &Path,
    vault_path: &Path,
    key: &[u8; 32],
    header: &VaultHeader,
) -> Result<(), String> {
    let mut last_err = None;
    for attempt in 0..40 {
        match encrypt_profile_to_file(profile, vault_path, key, header) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < 40 {
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }
    if let Some(err) = last_err {
        return Err(err);
    }
    wipe_dir_with_retry(profile, 40)
}

pub fn cleanup_old_lock_profiles(root: &Path, keep: Option<&Path>) {
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("lock-profile") {
                continue;
            }
            let path = entry.path();
            if keep.map(|keep| keep == path.as_path()).unwrap_or(false) {
                continue;
            }
            let _ = wipe_dir_with_retry(&path, 5);
        }
    }
}

pub fn cleanup_plaintext_dirs(root: &Path) {
    let profile = root.join(PROFILE_DIR_NAME);
    if profile.exists() {
        let _ = wipe_dir_with_retry(&profile, 20);
    }
    let tmp_vault = root.join(VAULT_FILE_NAME).with_extension("tmp");
    if tmp_vault.exists() {
        let _ = fs::remove_file(tmp_vault);
    }
    let legacy_slots = root.join("slots.json");
    if legacy_slots.exists() {
        let _ = wipe_file(&legacy_slots);
    }
    let legacy_slots_tmp = root.join("slots.json.tmp");
    if legacy_slots_tmp.exists() {
        let _ = wipe_file(&legacy_slots_tmp);
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if name.starts_with("slot-init-") || name.starts_with("rekey-profile-") {
                let _ = wipe_dir_with_retry(&entry.path(), 10);
            } else if name.starts_with("rekey-") && name.ends_with(".vault") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let vaults_dir = root.join("vaults");
    if let Ok(entries) = fs::read_dir(&vaults_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if name.starts_with("rekey-profile-") {
                let _ = wipe_dir_with_retry(&entry.path(), 10);
            } else if name.starts_with("rekey-") && name.ends_with(".vault") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cinny-vault-test-{}-{}",
            label,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn encrypts_profile_and_rejects_wrong_passphrase() {
        let root = temp_root("roundtrip");
        let profile = root.join(PROFILE_DIR_NAME);
        let vault = root.join(VAULT_FILE_NAME);
        let passphrase = "correct horse battery staple";

        let (key, header) = setup_new_vault(&root, &profile, &vault, passphrase).unwrap();
        fs::create_dir_all(profile.join("EBWebView").join("Default").join("Local Storage").join("leveldb"))
            .unwrap();
        fs::write(
            profile
                .join("EBWebView")
                .join("Default")
                .join("Local Storage")
                .join("leveldb")
                .join("secret.txt"),
            b"matrix account @hidden:example.org token=supersecret",
        )
        .unwrap();
        encrypt_profile_to_file(&profile, &vault, &key, &header).unwrap();

        let raw_vault = fs::read(&vault).unwrap();
        assert!(!raw_vault
            .windows(b"matrix account".len())
            .any(|window| window == b"matrix account"));
        assert!(!raw_vault
            .windows(b"EBWebView".len())
            .any(|window| window == b"EBWebView"));

        assert!(wipe_dir_with_retry(&profile, 5).is_ok());
        assert!(!profile.exists());

        assert!(decrypt_vault_to_profile(&vault, &profile, "wrong passphrase").is_err());
        assert!(!profile.exists());

        let (_key2, _header2) =
            decrypt_vault_to_profile(&vault, &profile, passphrase).unwrap();
        assert_eq!(
            fs::read(
                profile
                    .join("EBWebView")
                    .join("Default")
                    .join("Local Storage")
                    .join("leveldb")
                    .join("secret.txt")
            )
            .unwrap(),
            b"matrix account @hidden:example.org token=supersecret"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_tampered_vault() {
        let root = temp_root("tamper");
        let profile = root.join(PROFILE_DIR_NAME);
        let vault = root.join(VAULT_FILE_NAME);
        let passphrase = "another strong passphrase";

        let (key, header) = setup_new_vault(&root, &profile, &vault, passphrase).unwrap();
        fs::create_dir_all(
            profile
                .join("EBWebView")
                .join("Default")
                .join("Local Storage")
                .join("leveldb"),
        )
        .unwrap();
        fs::write(
            profile
                .join("EBWebView")
                .join("Default")
                .join("Local Storage")
                .join("leveldb")
                .join("data.bin"),
            b"hello world",
        )
        .unwrap();
        encrypt_profile_to_file(&profile, &vault, &key, &header).unwrap();

        let mut raw = fs::read(&vault).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        fs::write(&vault, raw).unwrap();

        assert!(decrypt_vault_to_profile(&vault, &profile, passphrase).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
