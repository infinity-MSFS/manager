// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The enroute charts Navigraph serves the EFB, in two families: Navigraph's
//! own, drawn from Jeppesen data, and the FAA's.
//!
//! The first are on developers.navigraph.com ("Enroute Charts"). The FAA's
//! are not: they are the series Navigraph's own client offers beside them
//! (`@navigraph/leaflet`, `NavigraphTileLayer`, preset type `FAA`), from a
//! second host behind the same cookies. Everything here about them, the
//! night recolouring included, is that client's.

use std::io::Cursor;

use infinity_efb_server::charts::{EnrouteLayer, EnrouteSet};
use infinity_navigraph::FaaChart;

/// The family names the EFB offers before the layers of the one picked.
const JEPPESEN: &str = "Jeppesen";
const FAA: &str = "FAA";

/// Navigraph's own tile sets, `(id, name)`: the tile server's layer is
/// `{id}.{day|night}`. High airways first, as an airliner's chart.
const NAVIGRAPH_LAYERS: [(&str, &str); 4] = [
    ("ifr.hi", "IFR High"),
    ("ifr.lo", "IFR Low"),
    ("vfr", "VFR"),
    ("world", "World"),
];
/// "18 being the deepest zoom level" (the same page).
const NAVIGRAPH_MAX_ZOOM: u8 = 18;

/// The FAA's series, `(id, name, series)`, in the order of Navigraph's own.
/// The names are the same on purpose: the EFB keeps the kind of chart when
/// the crew change family.
const FAA_LAYERS: [(&str, &str, FaaChart); 3] = [
    ("faa.ifr.hi", "IFR High", FaaChart::IfrHigh),
    ("faa.ifr.lo", "IFR Low", FaaChart::IfrLow),
    ("faa.vfr", "VFR", FaaChart::Vfr),
];

/// Drawn under an FAA chart in place of the source's line: the charts are
/// the FAA's, not Navigraph's, and stop at the edge of what the FAA charts.
const FAA_ATTRIBUTION: &str =
    "FAA charts, United States only, served by Navigraph. Not for real-world navigation.";

/// Every enroute layer, Navigraph's own first: the EFB opens on the first.
pub(crate) fn enroute_set() -> EnrouteSet {
    let own = NAVIGRAPH_LAYERS
        .iter()
        .map(|(id, name)| EnrouteLayer::new(*id, *name).in_group(JEPPESEN));
    let faa = FAA_LAYERS.iter().map(|(id, name, chart)| {
        EnrouteLayer::new(*id, *name)
            .in_group(FAA)
            .with_max_zoom(chart.max_zoom())
            .with_attribution(FAA_ATTRIBUTION)
    });
    EnrouteSet {
        layers: own.chain(faa).collect(),
        max_zoom: NAVIGRAPH_MAX_ZOOM,
    }
}

/// The FAA series a layer id names, or `None` for one of Navigraph's own.
pub(crate) fn faa_chart(layer: &str) -> Option<FaaChart> {
    FAA_LAYERS
        .iter()
        .find(|(id, _, _)| *id == layer)
        .map(|(_, _, chart)| *chart)
}

/// CSS `hue-rotate(180deg)` (Filter Effects 1, the `hueRotate` matrix at
/// cos -1, sin 0), rows for red, green and blue. Each row sums to 1, so a
/// grey stays the grey it was.
const HUE_HALF_TURN: [[f32; 3]; 3] = [
    [-0.574, 1.430, 0.144],
    [0.426, 0.430, 0.144],
    [0.426, 1.430, -0.856],
];
/// CSS `brightness(0.6)`.
const VFR_NIGHT_BRIGHTNESS: f32 = 0.6;

fn channel(v: f32) -> u8 {
    // Finite by construction: a sum of three bytes' products.
    v.round().clamp(0.0, 255.0) as u8
}

/// An IFR chart's colour at night: `hue-rotate(180deg) invert(1)`, which
/// turns the white paper black and keeps each line's own hue.
fn ifr_night([r, g, b]: [u8; 3]) -> [u8; 3] {
    let rgb = [f32::from(r), f32::from(g), f32::from(b)];
    HUE_HALF_TURN.map(|row| {
        let turned: f32 = row.iter().zip(rgb).map(|(k, c)| k * c).sum();
        255 - channel(turned)
    })
}

/// A sectional's colour at night: `brightness(0.6)`. Inverted it would be
/// unreadable, its terrain tints being the chart.
fn vfr_night(rgb: [u8; 3]) -> [u8; 3] {
    rgb.map(|c| channel(f32::from(c) * VFR_NIGHT_BRIGHTNESS))
}

/// An FAA tile as it is shown at night. The FAA prints one chart, for a
/// white page; this is the recolouring Navigraph's own client gives it
/// (`.night .faa-ifr-tiles img { filter: hue-rotate(180deg) invert(1) }`,
/// `.night .faa-vfr-tiles img { filter: brightness(0.6) }`), done here
/// because the EFB's map is a canvas in a browser with no CSS filters.
/// Transparency is kept. A tile that cannot be read is returned as it came.
pub(crate) fn faa_night(chart: FaaChart, day: Vec<u8>) -> Vec<u8> {
    let Ok(decoded) = image::load_from_memory(&day) else {
        return day;
    };
    let mut tile = decoded.into_rgba8();
    for px in tile.pixels_mut() {
        let [r, g, b, a] = px.0;
        let [r, g, b] = match chart {
            FaaChart::Vfr => vfr_night([r, g, b]),
            FaaChart::IfrLow | FaaChart::IfrHigh => ifr_night([r, g, b]),
        };
        px.0 = [r, g, b, a];
    }
    let mut png = Vec::new();
    match tile.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png) {
        Ok(()) => png,
        Err(_) => day,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use infinity_efb_server::charts::valid_key;

    use super::*;

    fn png(pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut img = image::RgbaImage::new(pixels.len() as u32, 1);
        for (x, px) in pixels.iter().enumerate() {
            img.put_pixel(x as u32, 0, image::Rgba(*px));
        }
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn pixels(png: &[u8]) -> Vec<[u8; 4]> {
        image::load_from_memory(png)
            .unwrap()
            .into_rgba8()
            .pixels()
            .map(|p| p.0)
            .collect()
    }

    #[test]
    fn both_families_are_listed_navigraphs_own_first() {
        let set = enroute_set();
        let ids: Vec<&str> = set.layers.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "ifr.hi",
                "ifr.lo",
                "vfr",
                "world",
                "faa.ifr.hi",
                "faa.ifr.lo",
                "faa.vfr"
            ]
        );
        // Each id is one segment of the tile route.
        assert!(ids.iter().all(|id| valid_key(id)));
        let groups: Vec<Option<&str>> = set.layers.iter().map(|l| l.group.as_deref()).collect();
        assert_eq!(groups[..4], [Some(JEPPESEN); 4]);
        assert_eq!(groups[4..], [Some(FAA); 3]);

        // Navigraph's own go as deep as the server; the FAA's stop where
        // their series does, and carry their own credit.
        let zoom = |id: &str| set.layer(id).map(|l| set.max_zoom_of(l));
        assert_eq!(zoom("ifr.hi"), Some(18));
        assert_eq!(zoom("faa.ifr.hi"), Some(9));
        assert_eq!(zoom("faa.ifr.lo"), Some(10));
        assert_eq!(zoom("faa.vfr"), Some(11));
        assert_eq!(
            set.layer("world").and_then(|l| l.attribution.as_deref()),
            None
        );
        assert_eq!(
            set.layer("faa.vfr").and_then(|l| l.attribution.as_deref()),
            Some(FAA_ATTRIBUTION)
        );

        // A family change keeps the kind of chart: every FAA name is one of
        // Navigraph's own.
        for faa in &set.layers[4..] {
            assert!(
                set.layers[..4].iter().any(|own| own.name == faa.name),
                "{}",
                faa.name
            );
        }
    }

    #[test]
    fn only_the_faa_ids_name_an_faa_series() {
        assert_eq!(faa_chart("faa.ifr.hi"), Some(FaaChart::IfrHigh));
        assert_eq!(faa_chart("faa.ifr.lo"), Some(FaaChart::IfrLow));
        assert_eq!(faa_chart("faa.vfr"), Some(FaaChart::Vfr));
        for own in ["ifr.hi", "ifr.lo", "vfr", "world", "faa", ""] {
            assert_eq!(faa_chart(own), None, "{own}");
        }
    }

    #[test]
    fn an_ifr_chart_at_night_is_black_paper_with_its_hues_kept() {
        assert_eq!(ifr_night([255, 255, 255]), [0, 0, 0], "paper");
        assert_eq!(ifr_night([0, 0, 0]), [255, 255, 255], "ink");
        assert_eq!(ifr_night([128, 128, 128]), [127, 127, 127], "a grey");
        // A blue airway stays blue, and bright enough to read on black.
        let [r, g, b] = ifr_night([0, 0, 255]);
        assert!(b > r && b > g && r > 200, "{r} {g} {b}");
        // A brown one stays on the red side.
        let [r, _, b] = ifr_night([150, 90, 40]);
        assert!(r > b, "{r} {b}");
    }

    #[test]
    fn a_sectional_at_night_is_dimmed_not_inverted() {
        assert_eq!(vfr_night([255, 255, 255]), [153, 153, 153]);
        assert_eq!(vfr_night([0, 0, 0]), [0, 0, 0]);
        assert_eq!(vfr_night([100, 200, 50]), [60, 120, 30]);
    }

    #[test]
    fn a_night_tile_is_a_png_of_the_same_size_with_its_alpha_kept() {
        let day = png(&[[255, 255, 255, 255], [0, 0, 0, 255], [10, 20, 30, 0]]);
        let ifr = faa_night(FaaChart::IfrHigh, day.clone());
        assert!(ifr.starts_with(b"\x89PNG"));
        let px = pixels(&ifr);
        assert_eq!(px[0], [0, 0, 0, 255]);
        assert_eq!(px[1], [255, 255, 255, 255]);
        assert_eq!(px[2][3], 0, "a clear pixel stays clear");
        assert_eq!(px.len(), 3);

        let vfr = pixels(&faa_night(FaaChart::Vfr, day));
        assert_eq!(vfr[0], [153, 153, 153, 255]);
        assert_eq!(vfr[1], [0, 0, 0, 255]);
    }

    #[test]
    fn a_tile_that_cannot_be_read_is_served_as_it_came() {
        let junk = b"not an image".to_vec();
        assert_eq!(faa_night(FaaChart::IfrLow, junk.clone()), junk);
        assert_eq!(faa_night(FaaChart::Vfr, Vec::new()), Vec::<u8>::new());
    }
}
