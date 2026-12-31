// Count only in the benchmark executable, never in a host linking the library.
#[cfg(not(feature = "driver-allocator"))]
#[global_allocator]
static GLOBAL: sunrise_media_engine::CountingAllocator = sunrise_media_engine::CountingAllocator;

fn main() -> anyhow::Result<()> {
    sunrise_media_engine::run_cli()
}
