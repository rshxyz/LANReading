mod archive;
#[expect(
    unsafe_code,
    reason = "narrow bindings to the Flatpak runtime's libarchive"
)]
mod rar;
#[path = "../shared/mod.rs"]
mod shared;

use lanreading::{
    Error,
    comic::MAX_PAGE_BYTES,
    conversion::WorkerFailure as Failure,
    decoder::{restrict_converter, serve_archive},
};
use rawzip::ZipArchiveWriter;
use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    os::fd::AsFd,
    process::ExitCode,
    rc::Rc,
};

fn main() -> ExitCode {
    if !shared::close_inherited_fds() || !rar::init_locale() {
        return ExitCode::from(Failure::Sandbox as u8);
    }
    let mut args = std::env::args_os().skip(1);
    let large = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(arg), None) if arg == "--large-image" => true,
        (Some(arg), None) if arg == "--convert" => {
            return match convert() {
                Ok(()) => ExitCode::SUCCESS,
                Err(failure) => ExitCode::from(failure as u8),
            };
        }
        _ => return ExitCode::FAILURE,
    };
    match serve_archive::<archive::RarArchive>(large) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn convert() -> Result<(), Failure> {
    let size = restrict_converter().map_err(|_| Failure::Sandbox)?;
    let file = File::from(
        io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|_| Failure::Sandbox)?,
    );
    let mut output = ZipArchiveWriter::new(BufWriter::new(io::stdout().lock()));
    let mut buffer = vec![0; 65536];
    archive::walk(Rc::new(file), size, true, |input, page| {
        if !page.supported {
            return Ok(());
        }
        if page.size > MAX_PAGE_BYTES {
            return Err(Error::Limit("page too large"));
        }
        if page.size == 0 {
            return Err(Error::Archive);
        }
        let (mut file, config) = output
            .new_file(page.name.as_ref())
            .start()
            .map_err(io::Error::other)?;
        let mut data = config.wrap(&mut file);
        let mut left = page.size;
        loop {
            let count = input.read(&mut buffer).map_err(|_| Error::Archive)?;
            if count == 0 {
                break;
            }
            left = left.checked_sub(count as u64).ok_or(Error::Archive)?;
            data.write_all(&buffer[..count])?;
        }
        if left != 0 {
            return Err(Error::Archive);
        }
        let (_, descriptor) = data.finish().map_err(io::Error::other)?;
        file.finish(descriptor).map_err(io::Error::other)?;
        Ok(())
    })
    .map_err(|error| match error {
        Error::Io(_) => Failure::Write,
        Error::Empty => Failure::Empty,
        Error::UnsafePath => Failure::Unsafe,
        Error::DecoderLimit(_) | Error::Limit(_) => Failure::Limit,
        _ => Failure::Archive,
    })?;
    output
        .finish()
        .map_err(|_| Failure::Write)?
        .flush()
        .map_err(|_| Failure::Write)
}
