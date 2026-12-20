use std::{env, path::Path};

use anyhow::{Context, Result};
use factory_test_support::{interrupt, prepare_native_modules};

fn main() -> Result<()> {
    interrupt::listen_for_cancellation()?;
    let destination = env::var_os("BRUK_TEST_MODULES").context("run via pnpm test:native-sdk")?;
    prepare_native_modules(Path::new(&destination))
}
