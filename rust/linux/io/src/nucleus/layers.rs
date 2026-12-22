//! Windows' compatibility settings Nucleus changes.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Value {
    pub kind: u32,
    pub data: Vec<u8>,
}
pub trait Layers: Send {
    fn user(&self) -> &str;
    fn values(&mut self) -> Result<BTreeMap<String, Value>>;
    fn set(&mut self, name: &str, value: &Value) -> Result<()>;
    fn delete(&mut self, name: &str) -> Result<()>;
}
/// Nothing was changed, so nothing is left to put back.
pub fn put_back_to_leave(_folder: &Path) -> Result<()> {
    Ok(())
}
pub struct UserHive(super::Never);
impl UserHive {
    pub fn signed_in() -> Result<Self> {
        Err(super::unsupported())
    }
}
impl Layers for UserHive {
    fn user(&self) -> &str {
        match self.0 {}
    }
    fn values(&mut self) -> Result<BTreeMap<String, Value>> {
        match self.0 {}
    }
    fn set(&mut self, _name: &str, _value: &Value) -> Result<()> {
        match self.0 {}
    }
    fn delete(&mut self, _name: &str) -> Result<()> {
        match self.0 {}
    }
}
