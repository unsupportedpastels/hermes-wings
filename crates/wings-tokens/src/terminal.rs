//! Terminal text colors, matching the palette Hermes Desktop gives its terminals.

use crate::generated::ColorPair;

const fn pair(light: u32, dark: u32) -> ColorPair {
    ColorPair { light, dark }
}

pub const TEXT: ColorPair = pair(0x3333_33ff, 0xcccc_ccff);
pub const CURSOR: ColorPair = pair(0x3333_33ff, 0xcccc_ccff);
pub const SELECTION: ColorPair = pair(0xadd6_ff80, 0x264f_7866);

/// The sixteen named colors: eight normal, then eight bright.
pub const NAMED: [ColorPair; 16] = [
    pair(0x0000_00ff, 0x0000_00ff),
    pair(0xcd31_31ff, 0xcd31_31ff),
    pair(0x00bc_00ff, 0x0dbc_79ff),
    pair(0x9498_00ff, 0xe5e5_10ff),
    pair(0x0451_a5ff, 0x2472_c8ff),
    pair(0xbc05_bcff, 0xbc3f_bcff),
    pair(0x0598_bcff, 0x11a8_cdff),
    pair(0x5555_55ff, 0xe5e5_e5ff),
    pair(0x6666_66ff, 0x6666_66ff),
    pair(0xcd31_31ff, 0xf14c_4cff),
    pair(0x14ce_14ff, 0x23d1_8bff),
    pair(0xb5ba_00ff, 0xf5f5_43ff),
    pair(0x0451_a5ff, 0x3b8e_eaff),
    pair(0xbc05_bcff, 0xd670_d6ff),
    pair(0x0598_bcff, 0x29b8_dbff),
    pair(0xa5a5_a5ff, 0xe5e5_e5ff),
];
