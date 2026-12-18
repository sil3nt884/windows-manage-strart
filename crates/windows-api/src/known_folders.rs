//! Known-folder lookup.

use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_LocalAppData, FOLDERID_Profile,
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Programs, FOLDERID_PublicDesktop,
    FOLDERID_RoamingAppData, FOLDERID_UserProfiles, FOLDERID_Windows, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::{Context, OsError, wide};

/// Folders the application needs to know about, resolved through the shell rather than the
/// environment (which a caller can set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownFolder {
    Windows,
    ProgramFiles,
    ProgramFilesX86,
    ProgramData,
    UserProfiles,
    Profile,
    Desktop,
    PublicDesktop,
    Documents,
    RoamingAppData,
    LocalAppData,
    /// The current user's Start Menu programs.
    Programs,
    /// All users' Start Menu programs.
    CommonPrograms,
}

impl KnownFolder {
    fn id(self) -> &'static GUID {
        match self {
            Self::Windows => &FOLDERID_Windows,
            Self::ProgramFiles => &FOLDERID_ProgramFiles,
            Self::ProgramFilesX86 => &FOLDERID_ProgramFilesX86,
            Self::ProgramData => &FOLDERID_ProgramData,
            Self::UserProfiles => &FOLDERID_UserProfiles,
            Self::Profile => &FOLDERID_Profile,
            Self::Desktop => &FOLDERID_Desktop,
            Self::PublicDesktop => &FOLDERID_PublicDesktop,
            Self::Documents => &FOLDERID_Documents,
            Self::RoamingAppData => &FOLDERID_RoamingAppData,
            Self::LocalAppData => &FOLDERID_LocalAppData,
            Self::Programs => &FOLDERID_Programs,
            Self::CommonPrograms => &FOLDERID_CommonPrograms,
        }
    }
}

/// Resolves a known folder for the current user.
pub fn known_folder(folder: KnownFolder) -> Result<PathBuf, OsError> {
    // SAFETY: the returned string is CoTaskMemAlloc-ed; it is copied and freed before returning.
    unsafe {
        let p = SHGetKnownFolderPath(folder.id(), KF_FLAG_DEFAULT, None).context("SHGetKnownFolderPath")?;
        let path = wide::from_pwstr(p);
        CoTaskMemFree(Some(p.0.cast_const().cast()));
        Ok(PathBuf::from(path))
    }
}

/// `%ProgramData%`.
pub fn program_data() -> Result<PathBuf, OsError> {
    known_folder(KnownFolder::ProgramData)
}

#[cfg(test)]
mod tests {
    #[test]
    fn program_data_is_an_absolute_existing_directory() {
        let p = super::program_data().unwrap();
        assert!(p.is_absolute());
        assert!(p.is_dir());
    }

    #[test]
    fn system_folders_resolve() {
        use super::{KnownFolder, known_folder};
        let windows = known_folder(KnownFolder::Windows).unwrap();
        assert!(windows.join("System32").is_dir());
        assert!(known_folder(KnownFolder::ProgramFiles).unwrap().is_dir());
        assert!(known_folder(KnownFolder::Profile).unwrap().is_dir());
    }
}
