use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::dotenv;
use crate::console::{Choice, Console, clap};
use crate::crypt::{self, Cipher, Encrypter, KeyError};

/// Encrypt an environment file.
#[derive(clap::Parser)]
#[command(name = "env:encrypt")]
pub(super) struct EnvEncrypt {
    /// The encryption key, instead of a generated one.
    #[arg(long)]
    key: Option<String>,
    /// The encryption cipher.
    #[arg(long, default_value = "aes-256-cbc")]
    cipher: Cipher,
    /// The environment to encrypt, such as `production` for `.env.production`.
    #[arg(long, value_name = "ENVIRONMENT")]
    env: Option<String>,
    /// Replace an existing encrypted environment file.
    #[arg(long)]
    force: bool,
    /// Delete the environment file once it's encrypted.
    #[arg(long)]
    prune: bool,
    /// Encrypt each variable on its own line, keeping the names readable.
    #[arg(long)]
    readable: bool,
}

/// The environment file's name, or `None` when the environment isn't a plain name.
///
/// The name often comes from a CI variable, so separators and `..` are refused to keep the file in
/// the base path, and other characters are refused so the name is safe to print.
fn environment_file(env: Option<&str>) -> Option<String> {
    let Some(env) = env else {
        return Some(".env".to_owned());
    };

    is_plain_name(env).then(|| format!(".env.{env}"))
}

fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains("..")
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
}

#[crate::console::command]
impl EnvEncrypt {
    async fn handle(self, console: &mut Console) -> crate::Result<u8> {
        use crate::ErrorContext as _;

        let Some(name) = environment_file(self.env.as_deref()) else {
            console.error("`--env` must be a plain environment name, such as `production`");
            return Ok(1);
        };
        let encrypted_name = format!("{name}.encrypted");
        let base_path = &crate::config().app.base_path;
        let source = base_path.join(&name);
        let target = base_path.join(&encrypted_name);

        if !source.is_file() {
            console.error(format!("environment file `{name}` not found"));
            return Ok(1);
        }

        // `symlink_metadata` also sees a dangling link, which `exists` would let a write follow.
        let target_exists = target.symlink_metadata().is_ok();
        let update = self.readable && target_exists && !self.force;
        if target_exists && !self.force && !update {
            console.error(format!(
                "`{encrypted_name}` already exists; pass `--force` to replace it"
            ));
            return Ok(1);
        }

        let contents = std::fs::read_to_string(&source).with_context(|| format!("failed to read `{name}`"))?;
        // The readable format splits the file into its assignments, which only a valid file has.
        if self.readable
            && let Err(error) = dotenv::parse(&contents)
        {
            console.error(format!("`{name}`: {error}"));
            return Ok(1);
        }

        let key = match self.key {
            Some(key) => Some(key),
            None if update => Some(console.password("What is the encryption key?").default("").await?),
            None => ask_for_key(console).await?,
        };
        // An update must reuse the existing key; a generated one couldn't decrypt the file.
        if update && key.as_deref().is_none_or(str::is_empty) {
            console.error(format!(
                "the existing encryption key is required to update `{encrypted_name}`"
            ));
            return Ok(1);
        }
        let generated = key.is_none().then(|| Encrypter::generate_key(self.cipher));
        let encrypter = match encrypter(key.as_ref().or(generated.as_ref()).unwrap(), self.cipher) {
            Ok(encrypter) => encrypter,
            Err(error) => {
                console.error(error);
                return Ok(1);
            }
        };
        let previous = if update {
            Some(std::fs::read_to_string(&target).with_context(|| format!("failed to read `{encrypted_name}`"))?)
        } else {
            None
        };
        let encrypted = if self.readable {
            match readable(&contents, &encrypter, previous.as_deref()) {
                Ok(encrypted) => encrypted,
                Err(error) => {
                    console.error(format!("`{encrypted_name}`: {error}"));
                    return Ok(1);
                }
            }
        } else {
            encrypter.encrypt_string(&serialized(&contents))?
        };
        if previous.as_deref() != Some(encrypted.as_str()) {
            write_atomically(&target, encrypted.as_bytes(), 0o644)
                .with_context(|| format!("failed to write `{encrypted_name}`"))?;
        }
        console.success(format!("Environment encrypted to `{encrypted_name}`."));
        // A key the caller gave is never echoed, so it can't leak into CI logs.
        if let Some(key) = generated {
            console.line(format!("Key: {key}"));
        }

        // The key is out before the prune, so a failed delete can't lose the only copy of the key.
        if self.prune {
            std::fs::remove_file(&source).with_context(|| format!("failed to delete `{name}`"))?;
        }

        Ok(0)
    }
}

/// Each entry as `NAME=payload` on its own line, with the value encrypted exactly as written.
///
/// When updating a `previous` readable file, an unchanged value keeps its payload, so the file's
/// diff shows only the variables that changed. When nothing changed, `previous` comes back as is.
fn readable(contents: &str, encrypter: &Encrypter, previous: Option<&str>) -> Result<String, String> {
    let entries = previous
        .map(|previous| readable_entries(previous, encrypter))
        .transpose()?;
    let unchanged = entries.as_ref().map(|entries| {
        entries.iter().fold(String::new(), |mut unchanged, entry| {
            let _ = writeln!(unchanged, "{}={}", entry.name, entry.payload);
            unchanged
        })
    });
    let mut reusable: HashMap<String, Vec<ReadableEntry>> = HashMap::new();
    for entry in entries.unwrap_or_default() {
        reusable.entry(entry.name.clone()).or_default().push(entry);
    }

    let mut encrypted = String::new();
    for (_, entry) in dotenv::entries(contents) {
        let Some((name, value)) = entry.split_once('=') else {
            continue;
        };
        let candidates = reusable.get_mut(name);
        let reused = candidates.and_then(|candidates| {
            let position = candidates.iter().position(|previous| previous.value == value)?;
            Some(candidates.remove(position).payload)
        });
        let payload = match reused {
            Some(payload) => payload,
            None => encrypter
                .encrypt_string(value)
                .map_err(|error| format!("failed to encrypt `{name}`: {error}"))?,
        };
        let _ = writeln!(encrypted, "{name}={payload}");
    }

    match (previous, unchanged) {
        (Some(previous), Some(unchanged)) if unchanged == encrypted => Ok(previous.to_owned()),
        _ => Ok(encrypted),
    }
}

struct ReadableEntry {
    name: String,
    value: String,
    payload: String,
}

/// The entries of a readable file, each decrypted, so a wrong key or a corrupted line fails
/// before anything is written.
fn readable_entries(readable: &str, encrypter: &Encrypter) -> Result<Vec<ReadableEntry>, String> {
    if crypt::appears_encrypted(readable) {
        return Err("the file isn't in the readable format; pass `--force` to replace it".to_owned());
    }

    let mut entries = Vec::new();
    for (index, line) in lines(readable).enumerate() {
        let trimmed = line.trim_matches([' ', '\n', '\r', '\t', '\0', '\x0B']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let number = index + 1;
        let (name, payload) = line
            .split_once('=')
            .ok_or_else(|| format!("line {number} isn't a `NAME=payload` entry"))?;
        let value = encrypter
            .decrypt_string(payload)
            .map_err(|_| format!("line {number} can't be decrypted; check the key and the cipher"))?;
        entries.push(ReadableEntry {
            name: name.to_owned(),
            value,
            payload: payload.to_owned(),
        });
    }

    Ok(entries)
}

fn lines(contents: &str) -> impl Iterator<Item = &str> {
    contents.split("\r\n").flat_map(|line| line.split(['\r', '\n']))
}

/// The key the user types, or `None` to generate one, which is also the answer without interaction.
async fn ask_for_key(console: &mut Console) -> crate::Result<Option<String>> {
    let choice = console
        .choice(
            "What encryption key would you like to use?",
            [
                Choice::new("generate", "Generate a random encryption key"),
                Choice::new("ask", "Provide an encryption key"),
            ],
        )
        .default("generate")
        .await?;

    if choice == "generate" {
        return Ok(None);
    }

    Ok(Some(console.password("What is the encryption key?").await?))
}

/// Replaces `path` with `contents` through a temporary file in the same directory, so a crash never
/// leaves a truncated file, and a symbolic link at `path` is replaced rather than written through.
///
/// A new file gets `new_mode` on Unix; a replaced regular file keeps its mode.
fn write_atomically(path: &Path, contents: &[u8], new_mode: u32) -> std::io::Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);

    let directory = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = directory.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let existing = path.symlink_metadata().ok().filter(std::fs::Metadata::is_file);
        options.mode(existing.map_or(new_mode, |metadata| metadata.mode() & 0o7777));
    }
    #[cfg(not(unix))]
    let _ = new_mode;

    let written = options.open(&temporary).and_then(|mut file| {
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }

    written
}

/// An encrypter for the key, with errors that describe the given key instead of `APP_KEY`, and
/// never include it.
fn encrypter(key: &str, cipher: Cipher) -> Result<Encrypter, String> {
    Encrypter::new(key, cipher).map_err(|error| match error {
        KeyError::InvalidLength { cipher, length } => format!(
            "the encryption key is {length} bytes, but {cipher} needs {}",
            cipher.key_size()
        ),
        KeyError::InvalidEncoding => "the encryption key isn't valid base64".to_owned(),
        error => error.to_string(),
    })
}

/// The contents as a serialized string, the form Laravel's encrypted environment files hold.
fn serialized(contents: &str) -> String {
    format!("s:{}:\"{contents}\";", contents.len())
}

/// The contents of a [`serialized`] string, or `None` when it isn't exactly one.
fn unserialized(serialized: &str) -> Option<&str> {
    let rest = serialized.strip_prefix("s:")?;
    let (length, rest) = rest.split_once(':')?;
    if length.is_empty() || !length.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let contents = rest.strip_prefix('"')?.strip_suffix("\";")?;

    (contents.len() == length.parse::<usize>().ok()?).then_some(contents)
}

/// Decrypt an environment file.
#[derive(clap::Parser)]
#[command(name = "env:decrypt")]
pub(super) struct EnvDecrypt {
    /// The encryption key, instead of `LARAVEL_ENV_ENCRYPTION_KEY`.
    #[arg(long)]
    key: Option<String>,
    /// The encryption cipher.
    #[arg(long, default_value = "aes-256-cbc")]
    cipher: Cipher,
    /// The environment to decrypt, such as `production` for `.env.production.encrypted`.
    #[arg(long, value_name = "ENVIRONMENT")]
    env: Option<String>,
    /// The directory to write the decrypted file to, instead of the base path.
    #[arg(long, value_name = "DIRECTORY")]
    path: Option<PathBuf>,
    /// The name of the decrypted file, instead of the environment file's name.
    #[arg(long, value_name = "NAME")]
    filename: Option<String>,
    /// Replace an existing environment file.
    #[arg(long)]
    force: bool,
}

#[crate::console::command]
impl EnvDecrypt {
    async fn handle(self, console: &mut Console) -> crate::Result<u8> {
        use crate::ErrorContext as _;

        let Some(name) = environment_file(self.env.as_deref()) else {
            console.error("`--env` must be a plain environment name, such as `production`");
            return Ok(1);
        };
        let filename = self.filename.unwrap_or_else(|| name.clone());
        if !is_plain_name(&filename) {
            console.error("`--filename` must be a plain file name, such as `.env.local`");
            return Ok(1);
        }
        if filename.ends_with(".encrypted") {
            console.error("`--filename` can't end with `.encrypted`");
            return Ok(1);
        }

        let encrypted_name = format!("{name}.encrypted");
        let shown = self
            .path
            .as_deref()
            .map_or_else(|| PathBuf::from(&filename), |path| path.join(&filename));
        let shown = shown.display();
        let base_path = &crate::config().app.base_path;
        let source = base_path.join(&encrypted_name);
        let target = base_path
            .join(self.path.as_deref().unwrap_or(Path::new("")))
            .join(&filename);

        if !source.is_file() {
            console.error(format!("encrypted environment file `{encrypted_name}` not found"));
            return Ok(1);
        }

        if target.symlink_metadata().is_ok() && !self.force {
            console.error(format!("`{shown}` already exists; pass `--force` to replace it"));
            return Ok(1);
        }

        let key = match self.key.or_else(|| crate::config().app.env_encryption_key.clone()) {
            Some(key) => key,
            None => console.password("What is the decryption key?").default("").await?,
        };
        if key.is_empty() {
            console.error("a decryption key is required; pass `--key` or set `LARAVEL_ENV_ENCRYPTION_KEY`");
            return Ok(1);
        }
        let encrypter = match encrypter(&key, self.cipher) {
            Ok(encrypter) => encrypter,
            Err(error) => {
                console.error(error);
                return Ok(1);
            }
        };
        let encrypted =
            std::fs::read_to_string(&source).with_context(|| format!("failed to read `{encrypted_name}`"))?;
        let contents = if crypt::appears_encrypted(&encrypted) {
            let blob = encrypter
                .decrypt_string(&encrypted)
                .ok()
                .and_then(|serialized| unserialized(&serialized).map(str::to_owned));
            let Some(contents) = blob else {
                console.error(format!(
                    "`{encrypted_name}` can't be decrypted; check the key and the cipher"
                ));
                return Ok(1);
            };
            contents
        } else {
            match readable_entries(&encrypted, &encrypter) {
                Ok(entries) => entries.iter().fold(String::new(), |mut contents, entry| {
                    let _ = writeln!(contents, "{}={}", entry.name, entry.value);
                    contents
                }),
                Err(error) => {
                    console.error(format!("`{encrypted_name}`: {error}"));
                    return Ok(1);
                }
            }
        };
        write_atomically(&target, contents.as_bytes(), 0o600).with_context(|| format!("failed to write `{shown}`"))?;

        console.success(format!("Environment decrypted to `{shown}`."));

        Ok(0)
    }
}
