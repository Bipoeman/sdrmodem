//! Data-driven device parameters. Each backend describes its settings with [`ParamDesc`];
//! the GUI sidebar and profile loader are generated from these descriptions.

use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum ParamValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl ParamValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ParamValue::Bool(b) => Some(*b),
            ParamValue::Int(i) => Some(*i != 0),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            ParamValue::Int(i) => Some(*i as f64),
            ParamValue::Float(f) => Some(*f),
            ParamValue::Bool(b) => Some(*b as i64 as f64),
            ParamValue::Text(t) => t.parse().ok(),
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().map(|f| f.round() as i64)
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            ParamValue::Text(t) => Some(t),
            _ => None,
        }
    }
}

impl fmt::Display for ParamValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParamValue::Bool(b) => write!(f, "{b}"),
            ParamValue::Int(i) => write!(f, "{i}"),
            ParamValue::Float(x) => write!(f, "{x}"),
            ParamValue::Text(t) => f.write_str(t),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ParamKind {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    /// Continuous range, or a fixed set of allowed values (e.g. RTL tuner gains).
    Float {
        min: f64,
        max: f64,
        values: Option<Vec<f64>>,
    },
    /// One of several named options.
    Choice(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParamDesc {
    /// Stable key used in profiles (`[device.params] lna_gain = 10`).
    pub id: &'static str,
    pub label: &'static str,
    /// Sidebar section.
    pub group: &'static str,
    pub kind: ParamKind,
    pub unit: &'static str,
    pub tooltip: &'static str,
    pub default: ParamValue,
    /// Only meaningful when another parameter has a given value, e.g. manual gains when
    /// `gain_mode = "manual"`: (param id, required value).
    pub visible_when: Option<(&'static str, &'static str)>,
}

impl ParamDesc {
    /// Validate/coerce a value for this parameter.
    pub fn coerce(&self, v: &ParamValue) -> Result<ParamValue, String> {
        match &self.kind {
            ParamKind::Bool => v.as_bool().map(ParamValue::Bool).ok_or_else(|| self.err(v)),
            ParamKind::Int { min, max } => {
                let i = v.as_i64().ok_or_else(|| self.err(v))?;
                if i < *min || i > *max {
                    return Err(format!("{}: {i} outside {min}..={max}", self.id));
                }
                Ok(ParamValue::Int(i))
            }
            ParamKind::Float { min, max, values } => {
                let f = v.as_f64().ok_or_else(|| self.err(v))?;
                if let Some(vals) = values {
                    // Snap to the nearest allowed value.
                    let best = vals
                        .iter()
                        .copied()
                        .min_by(|a, b| (a - f).abs().total_cmp(&(b - f).abs()))
                        .ok_or_else(|| self.err(v))?;
                    return Ok(ParamValue::Float(best));
                }
                if f < *min || f > *max {
                    return Err(format!("{}: {f} outside {min}..={max}", self.id));
                }
                Ok(ParamValue::Float(f))
            }
            ParamKind::Choice(opts) => {
                let t = v.to_string();
                if opts.iter().any(|o| o.eq_ignore_ascii_case(&t)) {
                    Ok(ParamValue::Text(t.to_ascii_lowercase()))
                } else {
                    Err(format!(
                        "{}: '{t}' is not one of {}",
                        self.id,
                        opts.join(", ")
                    ))
                }
            }
        }
    }

    fn err(&self, v: &ParamValue) -> String {
        format!("{}: invalid value '{v}'", self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(kind: ParamKind) -> ParamDesc {
        ParamDesc {
            id: "x",
            label: "X",
            group: "g",
            kind,
            unit: "",
            tooltip: "",
            default: ParamValue::Int(0),
            visible_when: None,
        }
    }

    #[test]
    fn coercion() {
        let d = desc(ParamKind::Int { min: 0, max: 15 });
        assert_eq!(d.coerce(&ParamValue::Float(3.4)), Ok(ParamValue::Int(3)));
        assert!(d.coerce(&ParamValue::Int(16)).is_err());
        let d = desc(ParamKind::Float {
            min: 0.0,
            max: 50.0,
            values: Some(vec![0.0, 9.0, 14.4, 49.6]),
        });
        assert_eq!(d.coerce(&ParamValue::Int(13)), Ok(ParamValue::Float(14.4)));
        let d = desc(ParamKind::Choice(vec!["auto".into(), "manual".into()]));
        assert_eq!(
            d.coerce(&ParamValue::Text("Manual".into())),
            Ok(ParamValue::Text("manual".into()))
        );
        assert!(d.coerce(&ParamValue::Text("x".into())).is_err());
        assert_eq!(
            desc(ParamKind::Bool).coerce(&ParamValue::Int(1)),
            Ok(ParamValue::Bool(true))
        );
    }
}
