//! Bidirectional numeric-ID and `Identifier` registry (`net.minecraft.core.MappedRegistry`).

use std::collections::HashMap;

use thiserror::Error;

use super::Identifier;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RegistryError {
    #[error("registry {0} is frozen and cannot accept new entries")]
    Frozen(Identifier),
    #[error("duplicate identifier {0} in registry")]
    DuplicateKey(Identifier),
}

/// A registry mapping sequential `u32` numeric IDs <-> `Identifier` <-> `T`.
#[derive(Debug, Clone)]
pub struct Registry<T> {
    name: Identifier,
    entries: Vec<(Identifier, T)>,
    by_id: HashMap<Identifier, u32>,
    frozen: bool,
}

impl<T> Registry<T> {
    pub fn new(name: Identifier) -> Self {
        Self {
            name,
            entries: Vec::new(),
            by_id: HashMap::new(),
            frozen: false,
        }
    }

    pub fn name(&self) -> &Identifier {
        &self.name
    }

    pub fn register(&mut self, key: Identifier, value: T) -> Result<u32, RegistryError> {
        if self.frozen {
            return Err(RegistryError::Frozen(self.name.clone()));
        }
        if self.by_id.contains_key(&key) {
            return Err(RegistryError::DuplicateKey(key));
        }
        let id = self.entries.len() as u32;
        self.by_id.insert(key.clone(), id);
        self.entries.push((key, value));
        Ok(id)
    }

    pub fn freeze(&mut self) {
        self.frozen = true;
    }

    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get_by_id(&self, id: u32) -> Option<&T> {
        self.entries.get(id as usize).map(|(_, v)| v)
    }

    pub fn get_key_by_id(&self, id: u32) -> Option<&Identifier> {
        self.entries.get(id as usize).map(|(k, _)| k)
    }

    pub fn id_of(&self, key: &Identifier) -> Option<u32> {
        self.by_id.get(key).copied()
    }

    pub fn get(&self, key: &Identifier) -> Option<&T> {
        self.id_of(key).and_then(|id| self.get_by_id(id))
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &Identifier, &T)> {
        self.entries
            .iter()
            .enumerate()
            .map(|(i, (k, v))| (i as u32, k, v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_lookup_and_freeze() {
        let mut reg = Registry::new(Identifier::parse("minecraft:block").unwrap());
        let air = Identifier::parse("minecraft:air").unwrap();
        let stone = Identifier::parse("minecraft:stone").unwrap();

        assert_eq!(reg.register(air.clone(), "air").unwrap(), 0);
        assert_eq!(reg.register(stone.clone(), "stone").unwrap(), 1);
        assert!(reg.register(stone.clone(), "dup").is_err());

        assert_eq!(reg.id_of(&stone), Some(1));
        assert_eq!(reg.get(&air), Some(&"air"));
        assert_eq!(reg.get_by_id(1), Some(&"stone"));

        reg.freeze();
        let dirt = Identifier::parse("minecraft:dirt").unwrap();
        assert!(matches!(
            reg.register(dirt, "dirt"),
            Err(RegistryError::Frozen(_))
        ));
    }
}
