use cs2_demo_analysis::{AnalysisSession, input::Request, reader};
use std::{fs::File, io::Read, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputError {
    Unavailable,
    NotAFile,
    TooLarge,
}

pub fn max_zip_bytes() -> u64 {
    reader::max_archive_bytes()
}

pub fn inspect(path: &Path) -> Result<reader::Inspection, InputError> {
    let bytes = read_zip(path)?;
    Ok(reader::inspect_zip(&bytes))
}

pub fn analyze(path: &Path, request: Request) -> Result<AnalysisSession, InputError> {
    let bytes = read_zip(path)?;
    Ok(reader::analyze_session(&bytes, request))
}

fn read_zip(path: &Path) -> Result<Vec<u8>, InputError> {
    read_file_bounded(path, max_zip_bytes())
}

pub(crate) fn read_file_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, InputError> {
    // Identify non-file inputs before opening them (e.g. a named pipe).
    if !path
        .metadata()
        .map_err(|_| InputError::Unavailable)?
        .is_file()
    {
        return Err(InputError::NotAFile);
    }
    let file = File::open(path).map_err(|_| InputError::Unavailable)?;
    let metadata = file.metadata().map_err(|_| InputError::Unavailable)?;
    if !metadata.is_file() {
        return Err(InputError::NotAFile);
    }
    if metadata.len() > limit {
        return Err(InputError::TooLarge);
    }

    let mut bytes = Vec::new();
    // Apply the ceiling to the actual read as well as the initial file size.
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| InputError::Unavailable)?;
    if bytes.len() as u64 > limit {
        return Err(InputError::TooLarge);
    }
    Ok(bytes)
}
