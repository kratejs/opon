//! Utilities for embedding JS modules.

use super::{ImportAttributes, Loader, Resolver, util::resolve_simple};
use crate::{Ctx, Error, Module, Result, markers::ParallelSend};
use alloc::string::String;
use core::ops::Deref;

/// The module data which contains bytecode
///
/// Bytecode that is known to come from this crate.
#[derive(Debug, Clone, Copy)]
pub struct Bytecode(&'static [u8]);

impl Bytecode {
    /// # Safety
    /// See [`Module::load`]: the bytes were written by
    /// [`Module::write`], or by the [`embed`](macro@crate::embed) macro.
    pub const unsafe fn new_unchecked(bytes: &'static [u8]) -> Self {
        Bytecode(bytes)
    }
}

/// Bundle data that contains bytecode.
///
/// # Safety
/// The bytecode is what [`Bytecode::new_unchecked`] requires.
pub unsafe trait HasByteCode<'bc> {
    fn get_bytecode(&self) -> &'bc [u8];
}

// SAFETY: by the contract of `new_unchecked`.
unsafe impl HasByteCode<'static> for Bytecode {
    fn get_bytecode(&self) -> &'static [u8] {
        self.0
    }
}

/// The alias for compiled modules represented as a static const arrays
///
/// The element is a tuple of `(module_name, module_data)`.
pub type ScaBundleData<D> = &'static [(&'static str, D)];

#[cfg(feature = "phf")]
/// The alias for compiled modules represented as a perfect hash maps
///
/// The key is a module name and the value is a module data.
pub type PhfBundleData<D> = &'static phf::Map<&'static str, D>;

/// The resolver and loader for bundles of compiled modules
#[derive(Debug, Clone, Copy)]
pub struct Bundle<T>(pub T);

impl<T> Deref for Bundle<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<D> Resolver for Bundle<ScaBundleData<D>>
where
    Self: ParallelSend,
{
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String> {
        let path = resolve_simple(base, name);
        if self.iter().any(|(name, _)| *name == path) {
            Ok(path)
        } else {
            Err(Error::new_resolving(base, name))
        }
    }
}

#[cfg(feature = "phf")]
impl<D> Resolver for Bundle<PhfBundleData<D>>
where
    Self: ParallelSend,
{
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String> {
        let path = resolve_simple(base, name);
        if self.contains_key(path.as_str()) {
            Ok(path)
        } else {
            Err(Error::new_resolving(base, name))
        }
    }
}

impl<D> Loader for Bundle<ScaBundleData<D>>
where
    D: HasByteCode<'static>,
    Self: ParallelSend,
{
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<crate::loader::ImportAttributes<'js>>,
    ) -> Result<Module<'js>> {
        if let Some((_, x)) = self.iter().find(|(module_name, _)| *module_name == name) {
            // SAFETY: by the contract of `HasByteCode`.
            let module = unsafe { Module::load_static(ctx.clone(), x.get_bytecode())? };
            return Ok(module);
        }
        Err(Error::new_loading(name))
    }
}

#[cfg(feature = "phf")]
impl<D> Loader for Bundle<PhfBundleData<D>>
where
    D: HasByteCode<'static>,
    Self: ParallelSend,
{
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<crate::loader::ImportAttributes<'js>>,
    ) -> Result<Module<'js>> {
        if let Some(x) = self.get(name) {
            // SAFETY: by the contract of `HasByteCode`.
            let module = unsafe { Module::load_static(ctx.clone(), x.get_bytecode())? };
            return Ok(module);
        }
        Err(Error::new_loading(name))
    }
}
