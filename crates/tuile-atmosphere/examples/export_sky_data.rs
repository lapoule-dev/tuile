// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! Writes the sky's data a server serves, each file under the name it is
//! asked for ([`tuile_atmosphere::data::SkyAsset::file_name`]).
//!
//! ```text
//! cargo run -p tuile-atmosphere --example export_sky_data -- <directory>
//! ```

use tuile_atmosphere::data::{Embedded, SkyAsset, SkyDataFetcher};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::path::PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: export_sky_data <directory>")?,
    );
    std::fs::create_dir_all(&directory)?;
    for asset in SkyAsset::ALL {
        let bytes = pollster::block_on(Embedded.fetch(asset))?;
        let path = directory.join(asset.file_name());
        std::fs::write(&path, &bytes)?;
        println!("{}", path.display());
    }
    Ok(())
}
