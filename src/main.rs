/// mimalloc serves the VM's many small, short-lived allocations faster than the system allocator.
#[cfg(all(feature = "mimalloc", not(target_family = "wasm")))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> anyhow::Result<()> {
    matchbox::run()
}
