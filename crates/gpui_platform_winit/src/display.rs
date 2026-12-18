use std::hash::{DefaultHasher, Hash, Hasher};

use anyhow::Result;
use gpui::{Bounds, DisplayId, Pixels, PlatformDisplay, point, px, size};
use uuid::Uuid;
use winit::monitor::MonitorHandle;

/// A snapshot of a winit monitor.
///
/// winit monitors carry no stable identifier, so the id and UUID are derived
/// from the monitor's name and position, which stay stable for a given
/// display arrangement.
#[derive(Debug)]
pub struct WinitDisplay {
    interval: Option<std::time::Duration>,
    id: DisplayId,
    uuid: Uuid,
    bounds: Bounds<Pixels>,
}

impl WinitDisplay {
    pub(crate) fn new(handle: MonitorHandle) -> Self {
        let name = handle.name().unwrap_or_default();
        let position = handle.position();
        let physical_size = handle.size();
        let scale = handle.scale_factor() as f32;

        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        position.x.hash(&mut hasher);
        position.y.hash(&mut hasher);
        let hash = hasher.finish();

        let bounds = Bounds {
            origin: point(px(position.x as f32 / scale), px(position.y as f32 / scale)),
            size: size(
                px(physical_size.width as f32 / scale),
                px(physical_size.height as f32 / scale),
            ),
        };

        Self {
            interval: handle
                .refresh_rate_millihertz()
                .and_then(|mhz| gpui::refresh_interval_from_hz(mhz as f64 / 1000.)),
            id: DisplayId::new(hash),
            uuid: Uuid::new_v5(&Uuid::NAMESPACE_OID, &hash.to_le_bytes()),
            bounds,
        }
    }
}

impl PlatformDisplay for WinitDisplay {
    fn refresh_interval(&self) -> Option<std::time::Duration> {
        self.interval
    }
    fn id(&self) -> DisplayId {
        self.id
    }

    fn uuid(&self) -> Result<Uuid> {
        Ok(self.uuid)
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}
