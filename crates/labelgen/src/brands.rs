//! Label brand profiles (color palette, header lockup, localized strings).

use anyhow::{Result, bail};

#[derive(Clone, Debug)]
pub struct BrandTexts {
    pub verify_hint: &'static str,
    pub public_cap: &'static str,
    pub scratch: &'static str,
    pub scratch_hint: &'static str,
    pub scratch_note: &'static str,
    pub scratch_caption: &'static str,
    pub footer: &'static str,
}

#[derive(Clone, Debug)]
pub struct Brand {
    pub id: &'static str,
    pub name: &'static str,
    pub line: &'static str,
    pub rgb: [f64; 3],
    pub dark: [f64; 3],
    pub emblem: bool,
    pub texts: BrandTexts,
}

pub const DEFAULT_BRAND: Brand = Brand {
    id: "geocoin",
    name: "GEOCOIN PARTS",
    line: "ANTI-COUNTERFEIT REGISTRY",
    rgb: [0.839, 0.659, 0.310],
    dark: [0.0, 0.0, 0.0],
    emblem: false,
    texts: BrandTexts {
        verify_hint: "Scan the outer QR to verify before installation",
        public_cap: "PUBLIC · verify on geocoin.network",
        scratch: "INSTALL CODE — under scratch",
        scratch_hint: "or type the code",
        // Bitcoin Base58 excludes 0, O, I, l — it DOES include '1'.
        scratch_note: "groups of 6, no 0/O/I/l",
        scratch_caption: "",
        footer: "geo:claim",
    },
};

pub const CANTABRIA_BRAND: Brand = Brand {
    id: "cantabria",
    name: "CANTABRIA LABS",
    line: "",
    rgb: [0.086, 0.361, 0.490],
    dark: [0.043, 0.118, 0.157],
    emblem: true,
    texts: BrandTexts {
        verify_hint: "Escanee el QR exterior para verificar antes de comprar",
        public_cap: "PÚBLICO · verifique en check.geocoin.network",
        scratch: "CÓDIGO DE ACTIVACIÓN — bajo la capa",
        scratch_hint: "o escriba el código",
        scratch_note: "grupos de 6, sin 0/O/I/l",
        scratch_caption: "Cantabria Labs SL · celebrate life",
        footer: "verificación",
    },
};

impl Brand {
    pub fn by_name(name: &str) -> Result<&'static Brand> {
        match name.trim() {
            "" | "geocoin" => Ok(&DEFAULT_BRAND),
            "cantabria" => Ok(&CANTABRIA_BRAND),
            other => bail!("unknown label brand {other:?} (supported: geocoin, cantabria)"),
        }
    }
}
