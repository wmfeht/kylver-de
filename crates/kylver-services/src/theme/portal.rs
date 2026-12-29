// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use crate::file_chooser::{
    FileChooserDialog, FileChooserFilter, FileChooserFilterRule, OpenFileRequest,
    open_file_via_portal,
};

pub use crate::file_chooser::{decode_file_uri, file_chooser_available, has_session_bus_env};

pub async fn choose_wallpaper_image_via_portal(
    handle_token: &str,
) -> Result<Option<PathBuf>, String> {
    let req = OpenFileRequest::single(FileChooserDialog::new(
        handle_token,
        "Choose Wallpaper Image",
        "Choose",
        vec![FileChooserFilter::new(
            "Images",
            vec![
                FileChooserFilterRule::mime("image/png"),
                FileChooserFilterRule::mime("image/jpeg"),
                FileChooserFilterRule::mime("image/webp"),
                FileChooserFilterRule::mime("image/bmp"),
                FileChooserFilterRule::mime("image/gif"),
            ],
        )],
    ));
    open_file_via_portal(&req).await
}
