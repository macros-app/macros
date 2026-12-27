pub mod collections;
pub mod control;
#[cfg(feature = "crypto")]
pub mod crypto;
pub mod io;
#[cfg(feature = "json")]
pub mod json;
pub mod modules;
#[cfg(feature = "network")]
pub mod network;
pub mod numeric;
#[cfg(feature = "ports")]
pub mod ports;
pub mod prelude;
#[cfg(feature = "regex")]
pub mod regex;
pub mod strings;
pub mod system;

use crate::runtime::VM;

pub struct StandardLibrary;

impl StandardLibrary {
    pub fn install(vm: &mut VM) {
        numeric::install(vm);
        collections::install(vm);
        strings::install(vm);
        control::install(vm);
        modules::install(vm);
        io::install(vm);
        #[cfg(feature = "ports")]
        ports::install(vm);
        #[cfg(feature = "json")]
        json::install(vm);
        system::install(vm);
        #[cfg(feature = "crypto")]
        crypto::install(vm);
        #[cfg(feature = "network")]
        network::install(vm);
        prelude::install(vm);
    }
}
