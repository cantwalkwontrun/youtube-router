//! Bounded launcher intents. Shortcuts contain opaque record IDs, never paths.
use crate::{Result, RouterError};
use std::ffi::OsString;

const MAX_ARGUMENTS: usize = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Intent {
    #[default]
    Default,
    Route,
    Background,
    Profiles,
    Profile(String),
}

impl Intent {
    pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Self> {
        // Inspect at most one argument beyond the supported shape. Never
        // silently ignore a suffix or consume an unbounded argument iterator.
        let values: Vec<_> = arguments.into_iter().take(MAX_ARGUMENTS + 1).collect();
        match values.as_slice() {
            [] => Ok(Self::Default),
            [flag] if flag == "--route" => Ok(Self::Route),
            [flag] if flag == "--background" => Ok(Self::Background),
            [flag] if flag == "--settings" || flag == "--profiles" => Ok(Self::Profiles),
            [flag, id] if flag == "--profile" => {
                let id = id
                    .to_str()
                    .filter(|id| crate::profile_registry::valid_id(id))
                    .ok_or(RouterError::InvalidSelection)?;
                Ok(Self::Profile(id.into()))
            }
            _ => Err(RouterError::InvalidSelection),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(values: &[&str]) -> Result<Intent> {
        Intent::parse(values.iter().map(OsString::from))
    }
    #[test]
    fn only_explicit_bounded_intents_are_accepted() {
        assert_eq!(parse(&[]).unwrap(), Intent::Default);
        assert_eq!(parse(&["--route"]).unwrap(), Intent::Route);
        assert_eq!(parse(&["--background"]).unwrap(), Intent::Background);
        assert_eq!(parse(&["--settings"]).unwrap(), Intent::Profiles);
        assert_eq!(parse(&["--profiles"]).unwrap(), Intent::Profiles);
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse(&["--profile", id]).unwrap(),
            Intent::Profile(id.into())
        );
        for values in [
            vec!["--profile"],
            vec!["--profile", ".."],
            vec!["--profile", "C:\\user"],
            vec!["--background", "--profile", id],
            vec!["--profile", id, "https://example.test/"],
            vec!["--unknown"],
            vec!["--profile", "0123456789ABCDEF0123456789ABCDEF"],
        ] {
            assert!(parse(&values).is_err());
        }
    }

    #[test]
    fn launcher_flags_and_profile_ids_have_one_exact_spelling_and_shape() {
        let id = "0123456789abcdef0123456789abcdef";
        for values in [
            vec![""],
            vec!["--PROFILE", id],
            vec!["--profile", ""],
            vec!["--profile", "0123456789abcdef0123456789abcdef "],
            vec!["--profile", "0123456789abcdef0123456789abcde\0"],
            vec!["--profile", "https://example.test/"],
            vec!["--profile=0123456789abcdef0123456789abcdef"],
            vec!["--settings", "--background"],
            vec!["--profiles", id],
            vec!["--background", "--background"],
            vec!["--profile", id, "--settings"],
            vec!["--profile", id, "--profile", id],
            vec!["--", "--background"],
        ] {
            assert!(parse(&values).is_err(), "{values:?}");
        }
        assert!(parse(&["--profile", &"f".repeat(4096)]).is_err());
    }

    #[test]
    fn argument_inspection_is_bounded_even_for_an_unending_iterator() {
        let mut consumed = 0;
        let result = Intent::parse(std::iter::from_fn(|| {
            consumed += 1;
            Some(OsString::from("--background"))
        }));
        assert!(result.is_err());
        assert_eq!(consumed, MAX_ARGUMENTS + 1);
    }

    #[test]
    fn non_unicode_arguments_are_not_lossily_interpreted() {
        use std::os::windows::ffi::OsStringExt;
        let invalid = OsString::from_wide(&[0xd800]);
        assert!(Intent::parse([invalid.clone()]).is_err());
        assert!(Intent::parse([OsString::from("--profile"), invalid]).is_err());
    }
}
