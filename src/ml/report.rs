//! `doctor`'s rows: printed as they are found, or gathered for `--json`.

use anyhow::Result;
use serde::Serialize;

/// The status strings the other vino apps' `doctor --json` use.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
enum Status {
    #[serde(rename = "ok")]
    Ok,
    #[serde(rename = "warn")]
    Warn,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "??")]
    Unknown,
}

#[derive(Serialize)]
struct Check {
    group: &'static str,
    name: &'static str,
    /// The same as `name`, which some of the family's readers know it by.
    label: &'static str,
    status: Status,
    detail: String,
    fix: &'static str,
}

#[derive(Serialize)]
struct Document<'a> {
    checks: &'a [Check],
    failed: Vec<&'static str>,
}

/// Without JSON each row is a `label:     detail` line, which the settings
/// window parses (pinned by `tests::a_plain_line_pads_the_label_to_one_column`).
pub struct Report {
    json: bool,
    checks: Vec<Check>,
}

fn plain_line(label: &str, detail: &str) -> String {
    format!("{:<10} {detail}", format!("{label}:"))
}

impl Report {
    pub fn new(json: bool) -> Self {
        Self {
            json,
            checks: Vec::new(),
        }
    }

    pub fn ok(&mut self, group: &'static str, label: &'static str, detail: impl Into<String>) {
        self.push(group, label, Status::Ok, detail.into(), "");
    }

    pub fn unknown(&mut self, group: &'static str, label: &'static str, detail: impl Into<String>) {
        self.push(group, label, Status::Unknown, detail.into(), "");
    }

    pub fn warn(
        &mut self,
        group: &'static str,
        label: &'static str,
        detail: impl Into<String>,
        fix: &'static str,
    ) {
        self.push(group, label, Status::Warn, detail.into(), fix);
    }

    pub fn fail(
        &mut self,
        group: &'static str,
        label: &'static str,
        detail: impl Into<String>,
        fix: &'static str,
    ) {
        self.push(group, label, Status::Fail, detail.into(), fix);
    }

    fn push(
        &mut self,
        group: &'static str,
        label: &'static str,
        status: Status,
        detail: String,
        fix: &'static str,
    ) {
        if !self.json {
            println!("{}", plain_line(label, &detail));
        }
        self.checks.push(Check {
            group,
            name: label,
            label,
            status,
            detail,
            fix,
        });
    }

    /// `{"checks": [...], "failed": [...]}`, `failed` naming the checks that
    /// FAILed, as the other vino apps' does.
    pub fn to_json(&self) -> Result<String> {
        let failed = self
            .checks
            .iter()
            .filter(|c| c.status == Status::Fail)
            .map(|c| c.label)
            .collect();
        Ok(serde_json::to_string_pretty(&Document {
            checks: &self.checks,
            failed,
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_line_pads_the_label_to_one_column() {
        assert_eq!(plain_line("npu", "none"), "npu:       none");
        assert_eq!(plain_line("installed", "x"), "installed: x");
        assert_eq!(plain_line("npu prefix", "x"), "npu prefix: x");
    }

    #[test]
    fn json_names_only_the_failed_checks() {
        let mut report = Report::new(true);
        report.ok("runtime", "prefix", "/p");
        report.warn("npu", "driver", "none", "install it");
        report.unknown("model", "parity", "not checked yet");
        report.fail("runtime", "probe", "NPU not available", "pick another");
        let got: serde_json::Value = serde_json::from_str(&report.to_json().unwrap()).unwrap();
        assert_eq!(got["failed"], serde_json::json!(["probe"]));
        let statuses: Vec<&str> = got["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["status"].as_str().unwrap())
            .collect();
        assert_eq!(statuses, ["ok", "warn", "??", "FAIL"]);
        assert_eq!(
            got["checks"][3],
            serde_json::json!({
                "group": "runtime",
                "name": "probe",
                "label": "probe",
                "status": "FAIL",
                "detail": "NPU not available",
                "fix": "pick another",
            })
        );
    }
}
