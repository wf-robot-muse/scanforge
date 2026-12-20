//! Units: declaration, labelling, and scaling.
//!
//! PLY files carry **no unit information** — a coordinate of `1.0` might be
//! a meter, a foot, or a millimeter, and nothing in the file says which.
//! PlyForge therefore refuses to convert until the user declares the
//! units. Two forms are accepted everywhere (CLI `-u/--units`, GUI
//! dropdowns, web form):
//!
//! * `m` — "the PLY coordinates are meters." Coordinates are copied
//!   unchanged and the DXF header declares meters (AutoCAD `INSUNITS`).
//!   This is *label only*: if the DXF is later inserted into a feet-based
//!   drawing, AutoCAD rescales on insert because the label tells it to.
//! * `m:ft` — "the PLY is meters; give me feet." Coordinates are scaled
//!   during conversion and the DXF is labelled feet.
//!
//! Scaling only ever happens when the user explicitly names a different
//! target unit, so there is no silent double-scaling risk.

use crate::error::{ErrorKind, PlyError, Result};

/// A length unit PlyForge understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Millimeters.
    Millimeter,
    /// Centimeters.
    Centimeter,
    /// Meters.
    Meter,
    /// Kilometers.
    Kilometer,
    /// Inches.
    Inch,
    /// Feet (international foot, exactly 0.3048 m).
    Foot,
    /// Yards.
    Yard,
    /// Miles (statute mile, exactly 1609.344 m).
    Mile,
}

impl Unit {
    /// All supported units, smallest to largest (GUI dropdown order).
    pub const ALL: [Unit; 8] = [
        Unit::Millimeter,
        Unit::Centimeter,
        Unit::Meter,
        Unit::Kilometer,
        Unit::Inch,
        Unit::Foot,
        Unit::Yard,
        Unit::Mile,
    ];

    /// Short symbol used in `-u m:ft` notation and summaries.
    pub fn symbol(self) -> &'static str {
        match self {
            Unit::Millimeter => "mm",
            Unit::Centimeter => "cm",
            Unit::Meter => "m",
            Unit::Kilometer => "km",
            Unit::Inch => "in",
            Unit::Foot => "ft",
            Unit::Yard => "yd",
            Unit::Mile => "mi",
        }
    }

    /// Full English name (plural) for help text and the GUI.
    pub fn name(self) -> &'static str {
        match self {
            Unit::Millimeter => "millimeters",
            Unit::Centimeter => "centimeters",
            Unit::Meter => "meters",
            Unit::Kilometer => "kilometers",
            Unit::Inch => "inches",
            Unit::Foot => "feet",
            Unit::Yard => "yards",
            Unit::Mile => "miles",
        }
    }

    /// Length of one unit in meters (exact definitions where they exist).
    pub fn meters(self) -> f64 {
        match self {
            Unit::Millimeter => 0.001,
            Unit::Centimeter => 0.01,
            Unit::Meter => 1.0,
            Unit::Kilometer => 1000.0,
            Unit::Inch => 0.0254,
            Unit::Foot => 0.3048,
            Unit::Yard => 0.9144,
            Unit::Mile => 1609.344,
        }
    }

    /// AutoCAD `INSUNITS` header code for this unit.
    pub fn insunits_code(self) -> i32 {
        match self {
            Unit::Inch => 1,
            Unit::Foot => 2,
            Unit::Mile => 3,
            Unit::Millimeter => 4,
            Unit::Centimeter => 5,
            Unit::Meter => 6,
            Unit::Kilometer => 7,
            Unit::Yard => 10,
        }
    }

    /// Whether AutoCAD's `$MEASUREMENT` should be metric (1) or
    /// imperial (0) for drawings in this unit.
    pub fn is_metric(self) -> bool {
        matches!(
            self,
            Unit::Millimeter | Unit::Centimeter | Unit::Meter | Unit::Kilometer
        )
    }

    /// Parse one unit from a symbol or full name, case-insensitively.
    /// Accepts e.g. `m`, `meter`, `meters`, `metre`, `ft`, `foot`, `feet`,
    /// `in`, `inch`, `inches`, `"` is intentionally *not* accepted (it is
    /// a shell-quoting trap).
    pub fn parse(text: &str) -> Result<Unit> {
        let t = text.trim().to_ascii_lowercase();
        let unit = match t.as_str() {
            "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => Unit::Millimeter,
            "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => Unit::Centimeter,
            "m" | "meter" | "meters" | "metre" | "metres" => Unit::Meter,
            "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => Unit::Kilometer,
            "in" | "inch" | "inches" => Unit::Inch,
            "ft" | "foot" | "feet" => Unit::Foot,
            "yd" | "yard" | "yards" => Unit::Yard,
            "mi" | "mile" | "miles" => Unit::Mile,
            _ => {
                return Err(PlyError::new(
                    ErrorKind::InvalidOption,
                    format!(
                        "Unknown unit \"{text}\". PlyForge understands: mm, cm, m, km, \
                         in, ft, yd, mi (full names like \"meters\" and \"feet\" also \
                         work). Example: -u m labels the output meters; -u m:ft \
                         converts meters to feet."
                    ),
                ))
            }
        };
        Ok(unit)
    }
}

/// A declared unit pair: what the PLY coordinates are (`source`) and what
/// the DXF should be (`target`). When both are the same, conversion is
/// label-only and coordinates pass through unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Units {
    /// Unit the input PLY coordinates are expressed in.
    pub source: Unit,
    /// Unit the output DXF is expressed (and labelled) in.
    pub target: Unit,
}

impl Units {
    /// Label-only units: source and target are the same unit.
    pub fn label_only(unit: Unit) -> Self {
        Units {
            source: unit,
            target: unit,
        }
    }

    /// Parse `-u` notation: `m` (label only) or `m:ft` (scale + label).
    pub fn parse(text: &str) -> Result<Units> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(missing_units_error());
        }
        match trimmed.split_once(':') {
            None => Ok(Units::label_only(Unit::parse(trimmed)?)),
            Some((from, to)) => {
                if to.contains(':') {
                    return Err(PlyError::new(
                        ErrorKind::InvalidOption,
                        format!(
                            "Units \"{text}\" has too many parts. Use one unit to label \
                             only (-u m) or source:target to convert (-u m:ft)."
                        ),
                    ));
                }
                Ok(Units {
                    source: Unit::parse(from)?,
                    target: Unit::parse(to)?,
                })
            }
        }
    }

    /// Factor coordinates are multiplied by: 1.0 for label-only.
    pub fn scale_factor(self) -> f64 {
        self.source.meters() / self.target.meters()
    }

    /// True when coordinates pass through unchanged.
    pub fn is_label_only(self) -> bool {
        self.source == self.target
    }

    /// Short description for summaries, e.g. `m (label only)` or
    /// `m -> ft (scaled x3.28084)`.
    pub fn describe(self) -> String {
        if self.is_label_only() {
            format!(
                "{} (label only, coordinates unchanged)",
                self.source.symbol()
            )
        } else {
            format!(
                "{} -> {} (coordinates scaled x{:.6})",
                self.source.symbol(),
                self.target.symbol(),
                self.scale_factor()
            )
        }
    }
}

/// The error produced when conversion is attempted with no units declared.
/// Shared by CLI, GUI, and web so the wording is identical everywhere.
pub fn missing_units_error() -> PlyError {
    PlyError::new(
        ErrorKind::MissingUnits,
        "Units not declared, so PlyForge will not convert. PLY files carry no unit \
         information — a coordinate of 1.0 could be a meter, a foot, or a millimeter, \
         and guessing wrong would silently produce a drawing at the wrong size. Declare \
         the units: -u m labels the output meters without changing coordinates; \
         -u m:ft converts meters to feet. Supported units: mm, cm, m, km, in, ft, yd, \
         mi. Run plyforge --help for examples.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_label_and_scale_forms() {
        let label = Units::parse("m").unwrap();
        assert!(label.is_label_only());
        assert_eq!(label.scale_factor(), 1.0);

        let scaled = Units::parse("m:ft").unwrap();
        assert_eq!(scaled.source, Unit::Meter);
        assert_eq!(scaled.target, Unit::Foot);
        // 1 m = 3.280839895... ft exactly by the 0.3048 definition.
        assert!((scaled.scale_factor() - 3.280839895013123).abs() < 1e-12);
    }

    #[test]
    fn parse_full_names_and_case() {
        assert_eq!(Unit::parse("Feet").unwrap(), Unit::Foot);
        assert_eq!(Unit::parse("millimetres").unwrap(), Unit::Millimeter);
        assert_eq!(Units::parse(" meters : feet ").unwrap().target, Unit::Foot);
    }

    #[test]
    fn unknown_unit_is_descriptive() {
        let err = Unit::parse("furlongs").unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidOption);
        assert!(err.message.contains("furlongs"));
        assert!(err.message.contains("mm, cm, m, km"));
    }

    #[test]
    fn insunits_codes_match_autocad() {
        assert_eq!(Unit::Inch.insunits_code(), 1);
        assert_eq!(Unit::Foot.insunits_code(), 2);
        assert_eq!(Unit::Meter.insunits_code(), 6);
        assert_eq!(Unit::Millimeter.insunits_code(), 4);
    }
}
