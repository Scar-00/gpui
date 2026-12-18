//! Credential storage in the same OS stores, and the same format, as the
//! native backends, so an application can switch backends and keep its
//! saved credentials.
//!
//! Every function blocks or awaits the OS store and must run on the
//! background executor.

use anyhow::Result;

/// Windows Credential Manager generic credentials, keyed by target name.
#[cfg(target_os = "windows")]
mod imp {
    use anyhow::{Result, anyhow};
    use windows::{
        Win32::{
            Foundation::ERROR_NOT_FOUND,
            Security::Credentials::{
                CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
                CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
            },
        },
        core::{PCWSTR, PWSTR},
    };

    fn target_name(key: &str) -> Result<Vec<u16>> {
        anyhow::ensure!(
            !key.contains('\0'),
            "credential key contains a NUL character"
        );
        Ok(key.encode_utf16().chain(Some(0)).collect())
    }

    pub(crate) async fn write(key: String, username: String, password: Vec<u8>) -> Result<()> {
        // CredWriteW rejects larger blobs with an opaque RPC error.
        anyhow::ensure!(
            password.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
            "credential for {key} is {} bytes, which exceeds the Windows Credential Manager \
             limit of {CRED_MAX_CREDENTIAL_BLOB_SIZE} bytes",
            password.len()
        );
        let mut target_name = target_name(&key)?;
        let mut username = username.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_name.as_mut_ptr()),
            CredentialBlobSize: password.len() as u32,
            CredentialBlob: password.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(username.as_mut_ptr()),
            ..CREDENTIALW::default()
        };
        // SAFETY: every buffer the credential points to lives until the call
        // returns, and CredWriteW copies them.
        unsafe { CredWriteW(&credential, 0) }
            .map_err(|error| anyhow!("failed to write to the Windows Credential Manager: {error}"))
    }

    pub(crate) async fn read(key: String) -> Result<Option<(String, Vec<u8>)>> {
        let target_name = target_name(&key)?;
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: the target name is NUL-terminated and outlives the call.
        let result = unsafe {
            CredReadW(
                PCWSTR(target_name.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &mut credential,
            )
        };
        if let Err(error) = result {
            if error.code() == ERROR_NOT_FOUND.to_hresult() {
                return Ok(None);
            }
            return Err(error.into());
        }
        // SAFETY: CredReadW succeeded, so a non-null pointer is a valid
        // credential until CredFree. `UserName` and `CredentialBlob` are
        // optional and null when absent.
        let result = unsafe {
            let Some(credential) = credential.as_ref() else {
                return Ok(None);
            };
            let username = if credential.UserName.is_null() {
                Ok(String::new())
            } else {
                credential.UserName.to_string()
            };
            let password = if credential.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(
                    credential.CredentialBlob,
                    credential.CredentialBlobSize as usize,
                )
                .to_vec()
            };
            CredFree(std::ptr::from_ref(credential).cast());
            username.map(|username| Some((username, password)))
        };
        Ok(result?)
    }

    pub(crate) async fn delete(key: String) -> Result<()> {
        let target_name = target_name(&key)?;
        // SAFETY: the target name is NUL-terminated and outlives the call.
        unsafe { CredDeleteW(PCWSTR(target_name.as_ptr()), CRED_TYPE_GENERIC, None) }?;
        Ok(())
    }
}

/// The Secret Service, through the same `oo7` attributes as the native
/// Linux backend.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod imp {
    use anyhow::{Context as _, Result};

    const CREDENTIAL_KEY_ATTRIBUTE: &str = "credential-key";

    pub(crate) async fn write(key: String, username: String, password: Vec<u8>) -> Result<()> {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        keyring
            .create_item(
                &key,
                &[(CREDENTIAL_KEY_ATTRIBUTE, &key), ("username", &username)],
                password,
                true,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn read(key: String) -> Result<Option<(String, Vec<u8>)>> {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        let items = keyring
            .search_items(&[(CREDENTIAL_KEY_ATTRIBUTE, &key)])
            .await?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        let attributes = item.attributes().await?;
        let username = attributes
            .get("username")
            .context("Cannot find username in stored credentials")?;
        item.unlock().await?;
        let secret = item.secret().await?;
        Ok(Some((username.to_string(), secret.to_vec())))
    }

    pub(crate) async fn delete(key: String) -> Result<()> {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        let items = keyring
            .search_items(&[(CREDENTIAL_KEY_ATTRIBUTE, &key)])
            .await?;
        if let Some(item) = items.first() {
            item.delete().await?;
        }
        Ok(())
    }
}

/// The login keychain, through the helpers the native macOS backend uses.
#[cfg(target_os = "macos")]
mod imp {
    use anyhow::Result;
    use gpui_platform_apple::keychain;

    pub(crate) async fn write(key: String, username: String, password: Vec<u8>) -> Result<()> {
        Ok(keychain::write_credentials(&key, &username, &password)?)
    }

    pub(crate) async fn read(key: String) -> Result<Option<(String, Vec<u8>)>> {
        Ok(keychain::read_credentials(&key)?)
    }

    pub(crate) async fn delete(key: String) -> Result<()> {
        Ok(keychain::delete_credentials(&key)?)
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd"
)))]
mod imp {
    use anyhow::{Result, anyhow};

    pub(crate) async fn write(_key: String, _username: String, _password: Vec<u8>) -> Result<()> {
        Err(anyhow!(
            "credential storage is not supported by the winit platform on this OS"
        ))
    }

    pub(crate) async fn read(_key: String) -> Result<Option<(String, Vec<u8>)>> {
        Ok(None)
    }

    pub(crate) async fn delete(_key: String) -> Result<()> {
        Err(anyhow!(
            "credential storage is not supported by the winit platform on this OS"
        ))
    }
}

pub(crate) use imp::{delete, read, write};

/// Atomically writes unless the key already holds credentials for
/// `username`. Only the macOS keychain can guarantee atomicity, like the
/// native backends.
pub(crate) async fn write_if_not_exists(
    key: String,
    username: String,
    password: Vec<u8>,
) -> Result<bool> {
    #[cfg(target_os = "macos")]
    {
        Ok(
            gpui_platform_apple::keychain::write_credentials_if_not_exists(
                &key, &username, &password,
            )?,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (key, username, password);
        Err(anyhow::anyhow!(
            "this platform does not support atomic credential writes"
        ))
    }
}
