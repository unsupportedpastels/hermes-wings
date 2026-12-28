//! Hermes Desktop's background plates and card art as WebP.
//!
//! Written by `tools/convert_artwork.py`; see `docs/architecture/codegen-spec.md`.

macro_rules! plates {
    ($($name:ident => $file:literal),+ $(,)?) => {
        $(pub const $name: &[u8] = include_bytes!(concat!("../assets/artwork/", $file, ".webp"));)+
    };
}

plates! {
    ANGEL => "artwork-angel",
    ASCEND => "artwork-ascend",
    CATHEDRAL => "artwork-cathedral",
    FOREST => "artwork-forest",
    KARBORN => "artwork-karborn",
    LATTICE => "artwork-lattice",
    SWORD => "artwork-sword",
    THRONE => "artwork-throne",
    WING => "artwork-wing",
    WING_GHOST => "artwork-wing-ghost",
    CARD_LATTICE => "settings-agent-lattice",
}
