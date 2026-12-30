use std::fmt;
use std::str::FromStr;

use object_store::path::Path;

/// A relative object name: `/` separated segments of `[A-Za-z0-9._-]`, none empty, `.` or `..`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectKey(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyProblem {
    #[error("the key is empty")]
    Empty,
    #[error("the key is absolute")]
    Absolute,
    #[error("a segment is empty")]
    EmptySegment,
    #[error("a segment is `.` or `..`")]
    DotSegment,
    #[error("the character {0:?} is not allowed")]
    Character(char),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid object key {input:?}: {problem}")]
pub struct ObjectKeyError {
    pub input: String,
    pub problem: KeyProblem,
}

impl ObjectKey {
    pub fn new(key: impl Into<String>) -> Result<Self, ObjectKeyError> {
        let key = key.into();
        match find_problem(&key) {
            Some(problem) => Err(ObjectKeyError {
                input: key,
                problem,
            }),
            None => Ok(Self(key)),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn path(&self) -> Path {
        Path::from(self.0.as_str())
    }
}

fn find_problem(key: &str) -> Option<KeyProblem> {
    if key.is_empty() {
        return Some(KeyProblem::Empty);
    }
    if key.starts_with('/') {
        return Some(KeyProblem::Absolute);
    }
    if let Some(ch) = key
        .chars()
        .find(|ch| *ch != '/' && !ch.is_ascii_alphanumeric() && !matches!(ch, '.' | '_' | '-'))
    {
        return Some(KeyProblem::Character(ch));
    }
    key.split('/').find_map(|segment| match segment {
        "" => Some(KeyProblem::EmptySegment),
        "." | ".." => Some(KeyProblem::DotSegment),
        _ => None,
    })
}

impl FromStr for ObjectKey {
    type Err = ObjectKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl fmt::Display for ObjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_relative_names_of_safe_segments() {
        let rows = [
            ("single segment", "abc", None),
            ("nested", "nar/ab/cd.nar.zst", None),
            ("every allowed character", "A-z_0.9/x", None),
            ("empty", "", Some(KeyProblem::Empty)),
            ("absolute", "/abc", Some(KeyProblem::Absolute)),
            ("trailing slash", "abc/", Some(KeyProblem::EmptySegment)),
            ("double slash", "a//b", Some(KeyProblem::EmptySegment)),
            ("dot segment", "a/./b", Some(KeyProblem::DotSegment)),
            ("parent segment", "a/../b", Some(KeyProblem::DotSegment)),
            ("only parent", "..", Some(KeyProblem::DotSegment)),
            ("dots inside a name", "a..b", None),
            ("space", "a b", Some(KeyProblem::Character(' '))),
            ("backslash", "a\\b", Some(KeyProblem::Character('\\'))),
            (
                "non ascii",
                "a\u{e4}",
                Some(KeyProblem::Character('\u{e4}')),
            ),
        ];

        for (name, input, problem) in rows {
            match (ObjectKey::new(input), problem) {
                (Ok(key), None) => assert_eq!(key.as_str(), input, "{name}"),
                (Err(error), Some(problem)) => {
                    assert_eq!(error.problem, problem, "{name}");
                    assert!(error.to_string().contains(&format!("{input:?}")), "{name}");
                }
                (result, _) => panic!("{name}: unexpected {result:?}"),
            }
        }
    }
}
