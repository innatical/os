/// A photo that comes with the desktop. What's read from the picture is kept here, so nothing has to load it first.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Photo {
    pub id: &'static str,
    pub name: &'static str,
    pub by: &'static str,
    /// Accents that go with it, the best one first.
    pub colors: &'static [u32],
    /// The color along its top.
    pub edge: u32,
    /// Whether it's light behind the bar, the greeting and the names of apps.
    pub light: [bool; 3],
}

impl Photo {
    pub fn named(id: &str) -> Option<&'static Self> {
        PHOTOS.iter().find(|photo| photo.id == id)
    }
}

const fn photo(
    id: &'static str,
    name: &'static str,
    by: &'static str,
    colors: &'static [u32],
    edge: u32,
    light: [bool; 3],
) -> Photo {
    Photo { id, name, by, colors, edge, light }
}

#[rustfmt::skip]
pub const PHOTOS: &[Photo] = &[
    photo("burning-mountain", "Burning mountain", "Kaidi Guo", &[0xc06530, 0x51a3cc], 0x79a4bc, [true, true, false]),
    photo("mountain-by-the-lake", "Mountain by the lake", "Dustin Scarpitti", &[0x717673], 0x637d8c, [true, true, false]),
    photo("mountain-sunset", "Mountain sunset", "Andy Matthews", &[0x4d64ad, 0xa0456a], 0x081c52, [false, false, false]),
    photo("mountain-lake", "Mountain lake", "Aleksandra Boguslawska", &[0x2d6ca8, 0xa27533], 0x358cce, [true, true, false]),
    photo("lake-ripples", "Lake ripples", "Braxton Stuntz", &[0xc9875c, 0x097396], 0xd1d0d3, [true, true, false]),
    photo("wadi-rum", "Wadi Rum", "Peter Chisholm", &[0xd58047, 0x429eed], 0x389afa, [true, true, true]),
    photo("mountains-at-dusk", "Mountains at dusk", "Tobias Tullius", &[0x6d5c9c, 0xae74a6], 0xa9b2cf, [true, true, true]),
    photo("foggy-countryside", "Foggy countryside", "Ricardo Gomez Angel", &[0x007495, 0xc08d50], 0x174256, [false, false, true]),
    photo("sea-of-fog", "Sea of fog", "Yannick Pulver", &[0x6f757a], 0xe5e8ed, [true, true, true]),
    photo("fog-in-the-woods", "Fog in the woods", "Kash Goudarzi", &[0x747473], 0xdadada, [true, true, false]),
    photo("winding-river", "Winding river", "Martin Sattler", &[0x727578], 0x171b1e, [false, false, false]),
    photo("half-moon", "Half moon", "W.carter", &[0x336d9f], 0x24689e, [false, false, false]),
    photo("colorful-aurora", "Colorful aurora", "Alan Labisch", &[0x844f9c, 0x975532, 0x4dac90], 0x472466, [false, false, true]),
    photo("lofoten-aurora", "Lofoten aurora", "Johannes Groll", &[0x4e8b4b], 0x3d5b49, [false, true, false]),
    photo("aurora-over-trees", "Aurora over trees", "Vincent Guth", &[0x54a177, 0x865388], 0x1f0b22, [false, false, false]),
    photo("ice-cave", "Ice cave", "Jonatan Pie", &[0x177299], 0x010f16, [false, false, false]),
    photo("milky-way", "Milky Way", "Jeremy Thomas", &[0x6d5c9c, 0x925a8c], 0x222742, [false, false, false]),
    photo("shuttle-silhouette", "Shuttle silhouette", "NASA", &[0x3e80b1, 0xb65525], 0x445765, [false, true, false]),
    photo("clouds-over-the-pacific", "Clouds over the Pacific", "NASA", &[0x727578], 0x000000, [false, false, true]),
];
