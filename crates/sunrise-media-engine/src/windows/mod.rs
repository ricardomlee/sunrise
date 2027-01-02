#[cfg(feature = "bench")]
mod capture;
mod clock;
#[cfg(feature = "bench")]
mod direct;
#[cfg(feature = "bench")]
mod display;
#[cfg(feature = "bench")]
mod dxgi;
mod gpu;
mod idd;
mod live;
mod nvenc;
#[cfg(feature = "bench")]
mod power;
pub(crate) mod vdd_client;
pub use live::{VddFrame, VddSource};
pub use vdd_client::VddTarget;
#[cfg(feature = "bench")]
mod wgc;
#[cfg(feature = "bench")]
mod window;

pub use clock::Clock as CaptureClock;
#[cfg(feature = "bench")]
pub(crate) use direct::{Origin, texture_control};
#[cfg(feature = "bench")]
pub(crate) use idd::{pipeline_control, worker_control};
pub use nvenc::BgraEncoder;
#[cfg(feature = "bench")]
pub use window::{GpuReplay, ReplayWindow};
#[cfg(feature = "bench")]
mod measure;
#[cfg(feature = "bench")]
pub(crate) use measure::{quality, run};
