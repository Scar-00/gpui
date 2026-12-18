//! Desktop services winit doesn't expose on Linux and FreeBSD, through the
//! same portals and login manager signals as the native Linux backend.

use std::{os::fd::AsFd as _, path::PathBuf, time::Duration};

use anyhow::{Context as _, Result, anyhow};
use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
use futures::{StreamExt as _, channel::mpsc::UnboundedSender};
use gpui::{ActivityGuard, BackgroundExecutor};
use gpui_util::ResultExt as _;

use crate::platform::PowerEvent;

/// Forwards logind's `PrepareForSleep` signal until the bus closes.
pub(crate) async fn listen_for_sleep(sender: UnboundedSender<PowerEvent>) -> Result<()> {
    let connection = ashpd::zbus::Connection::system().await?;
    let proxy = ashpd::zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?;
    let mut sleep_events = proxy.receive_signal("PrepareForSleep").await?;
    while let Some(message) = sleep_events.next().await {
        let event = if message.body().deserialize::<bool>()? {
            PowerEvent::Sleep
        } else {
            PowerEvent::Wake
        };
        if sender.unbounded_send(event).is_err() {
            break;
        }
    }
    Ok(())
}

/// Asks the inhibit portal to prevent suspend until the guard drops. Gives
/// up after ten seconds, like the native backend, since portals can hang.
pub(crate) async fn inhibit_idle_sleep(
    reason: String,
    executor: BackgroundExecutor,
) -> Result<ActivityGuard> {
    let request = async {
        let proxy = InhibitProxy::new()
            .await
            .context("Idle sleep prevention portal is unavailable")?;
        let request = proxy
            .inhibit(
                None,
                InhibitFlags::SUSPEND,
                InhibitOptions::default().set_reason(reason.as_str()),
            )
            .await
            .context("Failed to request idle sleep prevention")?;
        request
            .response()
            .context("Idle sleep prevention request was rejected")?;
        anyhow::Ok(request)
    };
    let request = match futures::future::select(
        std::pin::pin!(request),
        executor.timer(Duration::from_secs(10)),
    )
    .await
    {
        futures::future::Either::Left((request, _)) => request?,
        futures::future::Either::Right(_) => {
            return Err(anyhow!(
                "Idle sleep prevention acquisition timed out after 10 seconds"
            ));
        }
    };
    Ok(ActivityGuard::new(move || {
        executor
            .spawn(async move {
                request
                    .close()
                    .await
                    .context("Failed to release idle sleep prevention")
                    .log_err();
            })
            .detach();
    }))
}

/// Shows `path` in the file manager through the OpenURI portal. Returns
/// whether the portal accepted it.
pub(crate) async fn reveal_path(path: PathBuf) -> bool {
    let Some(file) = std::fs::File::open(&path).log_err() else {
        return false;
    };
    match ashpd::desktop::open_uri::OpenDirectoryRequest::default()
        .send(&file.as_fd())
        .await
    {
        Ok(_) => true,
        Err(error) => {
            log::warn!(
                "failed to reveal {} through the portal: {error}",
                path.display()
            );
            false
        }
    }
}
