// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The geoid: how far mean sea level sits from the WGS84 ellipsoid.
//!
//! The sim's world, where the nose camera is placed, is measured from the
//! ellipsoid. `PLANE ALTITUDE` is measured from mean sea level. The two
//! differ by the geoid undulation, which runs from -107 m (south of India)
//! to +86 m (New Guinea) and is a different number at every airport: -27 m
//! at Austin, +15 m at Honolulu, +46 m at Heathrow.
//!
//! A pose built from the altitude alone is therefore off vertically by the
//! local undulation. The camera's station was first tuned at one airport
//! with that error inside it (20 Dec 2026, `up_m = -26.24` at KAUS), which
//! put the camera where it belongs there and tens of metres under the
//! ground wherever the geoid is higher. [`ellipsoid_height_m`] takes the
//! error out before the pose is built, so the station is the same distance
//! from the aircraft everywhere.
//!
//! The table is EGM2008, the model the sim documents for its own geoid
//! altitude reference, sampled every 15 arc-minutes from the 5 arc-minute
//! grid GeographicLib distributes (`egm2008-5.pgm`, public domain, NGA).
//! Bilinear interpolation of it is within 0.1 m RMS of that grid, 0.6 m at
//! 99.9 % of the earth and 2.5 m at worst (ocean trenches).

/// Centimetres, little-endian `i16`, row-major: rows from 90 N to 90 S,
/// columns from 0 E eastward, [`STEP_DEG`] apart. The column at 360 E is the
/// first one again and is not stored.
const TABLE: &[u8] = include_bytes!("../data/egm2008-15.i16");
const STEP_DEG: f64 = 0.25;
const ROWS: usize = 721;
const COLS: usize = 1440;
const CM_PER_M: f64 = 100.0;

const _: () = assert!(TABLE.len() == ROWS * COLS * 2);

fn node_m(row: usize, col: usize) -> f64 {
    let at = (row.min(ROWS - 1) * COLS + col % COLS) * 2;
    match TABLE.get(at..at + 2) {
        Some(&[lo, hi]) => f64::from(i16::from_le_bytes([lo, hi])) / CM_PER_M,
        _ => 0.0,
    }
}

/// The geoid undulation at a place, metres: mean sea level's height above
/// the WGS84 ellipsoid, negative where it lies below. 0 for a position that
/// is not a number.
pub fn undulation_m(lat_deg: f64, lon_deg: f64) -> f64 {
    if !lat_deg.is_finite() || !lon_deg.is_finite() {
        return 0.0;
    }
    let y = (90.0 - lat_deg.clamp(-90.0, 90.0)) / STEP_DEG;
    let x = lon_deg.rem_euclid(360.0) / STEP_DEG;
    let (row, col) = (y.floor(), x.floor());
    let (fy, fx) = (y - row, x - col);
    let (row, col) = (row as usize, col as usize);
    let north = node_m(row, col) * (1.0 - fx) + node_m(row, col + 1) * fx;
    let south = node_m(row + 1, col) * (1.0 - fx) + node_m(row + 1, col + 1) * fx;
    north * (1.0 - fy) + south * fy
}

/// Height above the WGS84 ellipsoid, metres, of a point `msl_m` above mean
/// sea level: what an ECEF position has to be built from.
pub fn ellipsoid_height_m(lat_deg: f64, lon_deg: f64, msl_m: f64) -> f64 {
    msl_m + undulation_m(lat_deg, lon_deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Austin-Bergstrom, where the camera's station was tuned.
    const KAUS: (f64, f64) = (30.1945, -97.6699);

    /// Read from the 5 arc-minute grid the table was sampled from.
    const AIRPORTS: [(&str, f64, f64, f64); 7] = [
        ("KAUS", KAUS.0, KAUS.1, -27.06),
        ("PHNL", 21.3187, -157.9224, 15.60),
        ("EGLL", 51.4706, -0.4619, 46.46),
        ("VIDP", 28.5665, 77.1031, -52.39),
        ("YSSY", -33.9461, 151.1772, 22.08),
        ("KSEA", 47.4490, -122.3093, -22.06),
        ("SBGR", -23.4356, -46.4731, -3.14),
    ];

    #[test]
    fn the_undulation_is_egm2008s_at_airports_on_every_continent() {
        for (name, lat, lon, want) in AIRPORTS {
            let got = undulation_m(lat, lon);
            assert!(
                (got - want).abs() < 0.5,
                "{name}: {got:.2} m, EGM2008 says {want:.2} m"
            );
        }
    }

    /// The defect this module answers: the spread between airports is the
    /// height error a pose built from `PLANE ALTITUDE` alone carries from
    /// one to the next.
    #[test]
    fn airports_differ_by_tens_of_metres() {
        let home = undulation_m(KAUS.0, KAUS.1);
        assert!(undulation_m(21.3187, -157.9224) - home > 40.0, "Honolulu");
        assert!(undulation_m(51.4706, -0.4619) - home > 70.0, "Heathrow");
    }

    #[test]
    fn longitude_wraps_and_the_poles_are_single_values() {
        let (lat, lon) = KAUS;
        assert_eq!(undulation_m(lat, lon), undulation_m(lat, lon + 360.0));
        assert_eq!(undulation_m(lat, lon), undulation_m(lat, lon - 360.0));
        assert_eq!(undulation_m(10.0, 0.0), undulation_m(10.0, 360.0));
        // Across the seam the table does not store: continuous.
        let seam = (undulation_m(10.0, -0.001) - undulation_m(10.0, 0.001)).abs();
        assert!(seam < 0.01, "{seam} m across the prime meridian");
        for lon in [0.0, 97.0, -120.5, 359.9] {
            assert!((undulation_m(90.0, lon) - 14.90).abs() < 0.01, "north pole");
            assert!(
                (undulation_m(-90.0, lon) + 30.15).abs() < 0.01,
                "south pole"
            );
        }
        // Past the poles is the pole, not a read off the end of the table.
        assert_eq!(undulation_m(95.0, 0.0), undulation_m(90.0, 0.0));
        assert_eq!(undulation_m(-95.0, 0.0), undulation_m(-90.0, 0.0));
    }

    #[test]
    fn every_node_is_a_height_the_earth_has() {
        for row in 0..ROWS {
            for col in 0..COLS {
                let n = node_m(row, col);
                assert!((-108.0..=86.0).contains(&n), "node {row},{col}: {n} m");
            }
        }
    }

    #[test]
    fn a_position_that_is_not_a_number_adds_nothing() {
        assert_eq!(undulation_m(f64::NAN, 0.0), 0.0);
        assert_eq!(undulation_m(0.0, f64::INFINITY), 0.0);
        assert_eq!(ellipsoid_height_m(f64::NAN, 0.0, 120.0), 120.0);
    }

    #[test]
    fn the_ellipsoid_height_is_the_altitude_plus_the_undulation() {
        let (lat, lon) = KAUS;
        // The field elevation, 542 ft.
        let h = ellipsoid_height_m(lat, lon, 165.2);
        assert!((h - (165.2 - 27.06)).abs() < 0.5, "{h} m");
    }
}
