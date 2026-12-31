#![forbid(unsafe_code)]

pub mod comic;
pub mod conversion;
pub mod decoder;
pub mod flatpak;
pub mod library;
pub mod process;
pub mod reading;
pub mod state;

pub const APP_NAME: &str = "LANReading";
pub const APP_ID: &str = "org.local.LANReading";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Could not read the selected file or folder.")]
    Io(#[from] std::io::Error),
    #[error("Share the comic or folder with Flatpak as read-only before opening it.")]
    ReadOnlyMount,
    #[error("This format is not supported. Open a CBZ, ZIP, CBR, RAR or image folder.")]
    Unsupported,
    #[error("The archive is damaged or uses an unsupported compression method.")]
    Archive,
    #[error("Solid RAR archives require sequential extraction. Try Conversion to create a CBZ.")]
    SolidRar,
    #[error("No supported image pages were found.")]
    Empty,
    #[error("This image is damaged or uses an unsupported format.")]
    Image,
    #[error("This page uses an unsupported image or video format.")]
    UnsupportedPage,
    #[error("A safety limit was exceeded: {0}.")]
    Limit(&'static str),
    #[error("A safety limit was exceeded. {0}")]
    DecoderLimit(#[from] decoder::DecoderLimit),
    #[error("This file or archive contains an unsafe path or symbolic link.")]
    UnsafePath,
    #[error("A background operation stopped unexpectedly.")]
    Worker,
    #[error("Could not launch the isolated comic decoder.")]
    DecoderLaunch,
    #[error("The isolated comic decoder did not send a valid startup reply.")]
    DecoderStartup,
    #[error("The isolated comic decoder could not enforce its sandbox.")]
    Sandbox,
    #[error("The isolated comic decoder stopped responding or sent an invalid reply.")]
    DecoderReply,
    #[error("This page requires the large-image decoder.")]
    LargeImage,
    #[error("Page preloading was cancelled.")]
    PreloadCancelled,
    #[error("This comic changed while it was open.")]
    SourceChanged,
    #[error(
        "Could not access saved data. To reset all preferences and saved data, choose Clear saved data in Settings."
    )]
    State,
    #[error("Saved settings changed in another window.")]
    PreferencesChanged,
    #[error("Paths with invalid UTF-8 can only be kept for this session.")]
    PathEncoding,
    #[error(
        "Disk saving is off for the affected data. Cleanup will be retried the next time the app opens."
    )]
    CleanupPending,
}

pub type Result<T> = std::result::Result<T, Error>;
