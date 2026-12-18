//! Namespaced resource identifier (`net.minecraft.resources.Identifier`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const DEFAULT_NAMESPACE: &str = "minecraft";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IdentifierError {
    #[error("invalid namespace in identifier: {0:?}")]
    InvalidNamespace(String),
    #[error("invalid path in identifier: {0:?}")]
    InvalidPath(String),
}

/// A validated `namespace:path` identifier (e.g. `minecraft:stone`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Identifier {
    namespace: String,
    path: String,
}

impl Identifier {
    pub fn new(
        namespace: impl Into<String>,
        path: impl Into<String>,
    ) -> Result<Self, IdentifierError> {
        let namespace = namespace.into();
        let path = path.into();
        if !is_valid_namespace(&namespace) {
            return Err(IdentifierError::InvalidNamespace(namespace));
        }
        if !is_valid_path(&path) {
            return Err(IdentifierError::InvalidPath(path));
        }
        Ok(Self { namespace, path })
    }

    pub fn with_default_namespace(path: impl Into<String>) -> Result<Self, IdentifierError> {
        Self::new(DEFAULT_NAMESPACE, path)
    }

    /// Parses `"namespace:path"` or `"path"` (defaulting namespace to `"minecraft"`).
    pub fn parse(input: &str) -> Result<Self, IdentifierError> {
        match input.split_once(':') {
            Some((ns, path)) => {
                let ns = if ns.is_empty() { DEFAULT_NAMESPACE } else { ns };
                Self::new(ns, path)
            }
            None => Self::with_default_namespace(input),
        }
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

pub fn is_valid_namespace_char(c: char) -> bool {
    matches!(c, 'a'..='z' | '0'..='9' | '_' | '-' | '.')
}

pub fn is_valid_path_char(c: char) -> bool {
    matches!(c, 'a'..='z' | '0'..='9' | '_' | '-' | '.' | '/')
}

pub fn is_valid_namespace(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_valid_namespace_char)
}

pub fn is_valid_path(s: &str) -> bool {
    !s.is_empty() && s.chars().all(is_valid_path_char)
}

impl fmt::Display for Identifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.namespace, self.path)
    }
}

impl FromStr for Identifier {
    type Err = IdentifierError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for Identifier {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Identifier {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_default_and_explicit() {
        let a = Identifier::parse("stone").unwrap();
        assert_eq!(a.namespace(), "minecraft");
        assert_eq!(a.path(), "stone");
        assert_eq!(a.to_string(), "minecraft:stone");

        let b = Identifier::parse("zcraft:blocks/custom_ore").unwrap();
        assert_eq!(b.namespace(), "zcraft");
        assert_eq!(b.path(), "blocks/custom_ore");

        let c = Identifier::parse(":dirt").unwrap();
        assert_eq!(c, Identifier::new("minecraft", "dirt").unwrap());
    }

    #[test]
    fn reject_invalid_chars() {
        assert!(Identifier::parse("Minecraft:stone").is_err());
        assert!(Identifier::parse("a/b:stone").is_err());
        assert!(Identifier::parse("minecraft:Stone").is_err());
        assert!(Identifier::parse("minecraft:").is_err());
    }
}
