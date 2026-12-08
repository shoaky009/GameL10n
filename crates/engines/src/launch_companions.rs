//! Locale Emulator configurations are original launch resources shared by engines.
use crate::{
    EngineError,
    discovery::Inventory,
    protocol::{EXE_EXTENSION, LOCALE_CONFIG_SUFFIX, locale_profile_path},
};

pub(crate) const PROFILE_PATTERN: &str = "*.exe.le.config";

pub(crate) fn is_locale_config(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(LOCALE_CONFIG_SUFFIX)
}

pub(crate) fn is_executable_profile(path: &str) -> bool {
    path.to_ascii_lowercase()
        .strip_suffix(LOCALE_CONFIG_SUFFIX)
        .is_some_and(|executable| executable.ends_with(EXE_EXTENSION))
}

pub(crate) fn profile_files(inventory: &Inventory) -> Vec<String> {
    inventory
        .files
        .iter()
        .filter(|file| is_executable_profile(&file.path))
        .map(|file| file.path.clone())
        .collect()
}

/// Detect an existing original profile that the selected resources omit.
pub(crate) fn missing_locale_profile(
    resources: &[String],
    mut original_exists: impl FnMut(&str) -> Result<bool, EngineError>,
) -> Result<Option<String>, EngineError> {
    for executable in resources
        .iter()
        .filter(|path| path.to_ascii_lowercase().ends_with(EXE_EXTENSION))
    {
        let profile = locale_profile_path(executable);
        if original_exists(&profile)?
            && !resources
                .iter()
                .any(|path| path.eq_ignore_ascii_case(&profile))
        {
            return Ok(Some(profile));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_profile_must_accompany_selected_executable() {
        let resource = "nested/Game.EXE".to_owned();
        let original_exists = |path: &str| {
            assert_eq!(path, "nested/Game.EXE.le.config");
            Ok(true)
        };
        assert_eq!(
            missing_locale_profile(std::slice::from_ref(&resource), original_exists).unwrap(),
            Some("nested/Game.EXE.le.config".into())
        );
        assert_eq!(
            missing_locale_profile(
                &[resource, "nested/game.exe.LE.CONFIG".into()],
                original_exists
            )
            .unwrap(),
            None
        );
    }
}
