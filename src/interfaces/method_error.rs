/* SPDX-License-Identifier: GPL-3.0-or-later */

use std::fmt;

use serde::Deserialize;

/// Any error a Varlink method replies with.
///
/// The error enums of the interfaces only match the errors of that interface, and those without
/// parameters only when the reply leaves `parameters` out. zlink takes a reply with any other
/// error, such as `io.systemd.System` for an errno, for a successful one without parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MethodError {
    pub error: String,
    #[serde(default)]
    parameters: Option<Parameters>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Parameters {
    #[serde(rename = "errnoName")]
    errno_name: Option<String>,
}

impl fmt::Display for MethodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.error)?;
        match self.parameters.as_ref().and_then(|p| p.errno_name.as_ref()) {
            Some(name) => write!(f, " ({name})"),
            None => Ok(()),
        }
    }
}
