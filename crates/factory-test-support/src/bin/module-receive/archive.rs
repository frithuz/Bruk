use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow};
use factory_module_api::artifact::CHUNK_BYTES;
use factory_test_support::{Archive, Listener};

use super::output::Output;

pub fn listen(port: u16, output: Arc<Output>) -> Result<Listener> {
    let storage = Mutex::new(Archive::default());
    Listener::bind(
        port,
        CHUNK_BYTES,
        Duration::from_secs(10),
        move |request, stop| {
            let (response, confirmation) = storage
                .lock()
                .map_err(|_| anyhow!("archive storage unavailable"))?
                .accept(&request.method, &request.path, &request.body);
            if let Some(item) = confirmation {
                let kind = if item.contents {
                    "Verified file"
                } else {
                    "Inventory"
                };
                output.line(
                    format_args!(
                        "{kind} {} {} {}",
                        item.version_id, item.byte_count, item.sha256
                    ),
                    Some(stop),
                )?;
            }
            Ok(response)
        },
    )
}
