//! Units: declaration, labelling, and scaling.
//!
//! The PLY format itself carries **no unit information** — a coordinate
//! of `1.0` might be a meter, a foot, or a millimeter. ScanForge
//! therefore refuses to convert until the units are declared, either by
//! the user or by the file itself: some exporters write a header comment
//! such as `comment units: meters`, and
//! [`declared_units_from_comments`] recognises that explicit declaration
//! (never a guess from coordinate magnitude). An explicit user
//! declaration always overrides the file's. Two forms are accepted
//! everywhere (CLI `-u/--units`, GUI dropdowns, web form):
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

/// A length unit ScanForge understands.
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
                        "Unknown unit \"{text}\". ScanForge understands: mm, cm, m, km, \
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

/// Units explicitly declared in PLY header comments, if any.
///
/// Recognises declarations of the form `units: meters`, `unit: ft`,
/// `units = m` (case-insensitive; symbols and full names; the value may
/// be quoted or bracketed) anywhere in a `comment` / `obj_info` line.
/// This is the *only* way a file can declare its units to ScanForge:
/// coordinate magnitude is never used to guess.
///
/// Returns `None` — safely, so the caller falls back to asking the
/// user — when there is no declaration, when the declared value is not
/// a supported unit (`units: furlongs`), or when declarations conflict
/// or are ambiguous (`units: m` in one comment and `units: ft` in
/// another, `units: m:ft`, `units: meters feet`). Repeating the same
/// declaration is fine. A bare mention without `:` or `=` (e.g.
/// "units are meters", "no units in file") is prose, not a declaration,
/// and is ignored rather than misread.
pub fn declared_units_from_comments(comments: &[String]) -> Option<Unit> {
    let mut declared: Option<Unit> = None;
    for comment in comments {
        let lower = comment.to_ascii_lowercase();
        let mut search_from = 0usize;
        while let Some(found) = find_unit_keyword(&lower, search_from) {
            let (keyword_end, value) = match parse_declaration(&lower, found) {
                Some(parsed) => parsed,
                None => {
                    // "unit(s)" mentioned without a `:`/`=` declaration
                    // after it: prose, keep scanning past the keyword.
                    search_from = found + 4;
                    continue;
                }
            };
            search_from = keyword_end;
            let unit = value?;
            match declared {
                None => declared = Some(unit),
                Some(previous) if previous == unit => {}
                // Conflicting declarations: trust neither.
                Some(_) => return None,
            }
        }
    }
    declared
}

/// Byte index of the next whole-word `unit`/`units` at or after `from`
/// in already-lowercased text, or `None`. Whole-word means the
/// neighbouring characters are not alphanumeric or `_`, so `subunits:`
/// and `unit_count:` do not count.
fn find_unit_keyword(lower: &str, from: usize) -> Option<usize> {
    let bytes = lower.as_bytes();
    let mut i = from;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"unit" {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after = i + 4;
            let after_ok = after >= bytes.len()
                || bytes[after] == b's'
                || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
            // "units" must also end at a word boundary.
            let plural_ok = after >= bytes.len()
                || bytes[after] != b's'
                || after + 1 >= bytes.len()
                || !(bytes[after + 1].is_ascii_alphanumeric() || bytes[after + 1] == b'_');
            if before_ok && after_ok && plural_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Parse one declaration starting at the `unit(s)` keyword at `start`
/// in lowercased text. Returns `(resume_index, value)` where `value`
/// is `Some(unit)` for a clean declaration and `None` for a
/// declaration-shaped but invalid/ambiguous one (`units: furlongs`,
/// `units: m:ft`) — the caller treats that as "no trustworthy
/// declaration". Returns `None` overall when the keyword is not
/// followed by `:` or `=`, i.e. it is prose, not a declaration.
fn parse_declaration(lower: &str, start: usize) -> Option<(usize, Option<Unit>)> {
    let bytes = lower.as_bytes();
    let mut i = start + 4;
    if i < bytes.len() && bytes[i] == b's' {
        i += 1;
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || (bytes[i] != b':' && bytes[i] != b'=') {
        return None;
    }
    i += 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_whitespace() || matches!(bytes[i], b'"' | b'\'' | b'[' | b'('))
    {
        i += 1;
    }
    let token_start = i;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    if token_start == i {
        // `units:` with no value word after it.
        return Some((i, None));
    }
    let token = &lower[token_start..i];
    // Immediately attached punctuation that changes the meaning:
    // `m:ft` (a pair, not a unit), `m/s`, `m2` (an area), `meter-seconds`.
    if i < bytes.len() && matches!(bytes[i], b':' | b'/' | b'-') {
        return Some((i, None));
    }
    if i < bytes.len() && bytes[i].is_ascii_digit() {
        return Some((i, None));
    }
    let unit = match Unit::parse(token) {
        Ok(unit) => unit,
        Err(_) => return Some((i, None)),
    };
    // A second unit word right after the value (`units: meters feet`,
    // `units: m, ft`) makes the declaration ambiguous. Full names and
    // symbols both count, except the prose words that are also symbols
    // when they follow a full name ("units: meters in the file").
    let mut j = i;
    while j < bytes.len()
        && (bytes[j].is_ascii_whitespace()
            || matches!(bytes[j], b',' | b';' | b'"' | b'\'' | b']' | b')'))
    {
        j += 1;
    }
    let next_start = j;
    while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
        j += 1;
    }
    if next_start < j {
        let next = &lower[next_start..j];
        if let Ok(other) = Unit::parse(next) {
            let prose = token.len() > 2 && matches!(next, "in" | "m");
            if other != unit && !prose {
                return Some((j, None));
            }
            if other == unit && next != token {
                // "units: m meters" restates the same unit; harmless.
            }
        }
    }
    Some((i, Some(unit)))
}

/// The error produced when conversion is attempted with no units declared
/// (neither by the user nor in the file header). Shared by CLI, GUI, and
/// web so the wording is identical everywhere.
pub fn missing_units_error() -> PlyError {
    PlyError::new(
        ErrorKind::MissingUnits,
        "Units not declared, so ScanForge will not convert. The PLY format carries no \
         unit information and this file does not declare units in its header — a \
         coordinate of 1.0 could be a meter, a foot, or a millimeter, and guessing \
         wrong would silently produce a drawing at the wrong size. Declare the \
         units: -u m labels the output meters without changing coordinates; \
         -u m:ft converts meters to feet. (A file whose header comment declares \
         units, e.g. \"units: meters\", is used as-is with output unchanged.) \
         Supported units: mm, cm, m, km, in, ft, yd, mi.",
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

    fn declared(comments: &[&str]) -> Option<Unit> {
        let owned: Vec<String> = comments.iter().map(|c| c.to_string()).collect();
        declared_units_from_comments(&owned)
    }

    #[test]
    fn declared_units_parse_variants() {
        assert_eq!(declared(&["units: meters"]), Some(Unit::Meter));
        assert_eq!(declared(&["unit: ft"]), Some(Unit::Foot));
        assert_eq!(declared(&["units = m"]), Some(Unit::Meter));
        assert_eq!(declared(&["Units: Feet"]), Some(Unit::Foot));
        assert_eq!(declared(&["UNITS=MM"]), Some(Unit::Millimeter));
        assert_eq!(
            declared(&["ScanForge test house mesh, units: meters"]),
            Some(Unit::Meter)
        );
        assert_eq!(
            declared(&["ScanForge calibration cube, units: feet, 10 x 10 x 10"]),
            Some(Unit::Foot)
        );
        assert_eq!(
            declared(&["length units: centimetres"]),
            Some(Unit::Centimeter)
        );
        assert_eq!(declared(&["units: \"inches\""]), Some(Unit::Inch));
        assert_eq!(declared(&["units = [yd]"]), Some(Unit::Yard));
        assert_eq!(declared(&["units:km"]), Some(Unit::Kilometer));
        assert_eq!(declared(&["units : miles."]), Some(Unit::Mile));
        // Same declaration repeated (symbol + name) agrees.
        assert_eq!(declared(&["units: m", "unit: meters"]), Some(Unit::Meter));
        assert_eq!(declared(&["units: meters (m)"]), Some(Unit::Meter));
        // Prose after a full name is not a second declaration.
        assert_eq!(declared(&["units: meters in the file"]), Some(Unit::Meter));
    }

    #[test]
    fn declared_units_absent_invalid_or_conflicting_is_none() {
        assert_eq!(declared(&[]), None);
        assert_eq!(declared(&["test tetrahedron"]), None);
        // Prose mentions without `:`/`=` are not declarations, and
        // must not be misread ("in" is the inch symbol).
        assert_eq!(declared(&["units are meters"]), None);
        assert_eq!(declared(&["no units in file"]), None);
        assert_eq!(declared(&["subunits: m"]), None);
        assert_eq!(declared(&["unit_count: 3"]), None);
        // Unsupported or missing values.
        assert_eq!(declared(&["units: furlongs"]), None);
        assert_eq!(declared(&["units:"]), None);
        assert_eq!(declared(&["units: 1.0"]), None);
        // Ambiguous forms.
        assert_eq!(declared(&["units: m:ft"]), None);
        assert_eq!(declared(&["units: meters feet"]), None);
        assert_eq!(declared(&["units: m, ft"]), None);
        assert_eq!(declared(&["units: m2"]), None);
        // Conflicting declarations trust neither, in either order,
        // within one comment or across comments.
        assert_eq!(declared(&["units: m", "units: ft"]), None);
        assert_eq!(declared(&["units: ft", "units: m"]), None);
        assert_eq!(declared(&["units: m; units: ft"]), None);
        // A valid declaration poisoned by an invalid one is unsafe.
        assert_eq!(declared(&["units: m", "units: furlongs"]), None);
    }

    #[test]
    fn insunits_codes_match_autocad() {
        assert_eq!(Unit::Inch.insunits_code(), 1);
        assert_eq!(Unit::Foot.insunits_code(), 2);
        assert_eq!(Unit::Meter.insunits_code(), 6);
        assert_eq!(Unit::Millimeter.insunits_code(), 4);
    }
}
