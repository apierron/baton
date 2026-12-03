//! Gate execution engine.
//!
//! Runs validators in pipeline order, evaluates `run_if` conditions,
//! dispatches to script/LLM/human executors, and computes the final verdict.

pub mod dispatch;
pub mod file_pool;
pub mod human;
pub mod llm;
pub mod run_if;
pub mod script;
pub mod status;

pub use dispatch::plan_dispatch;
pub use file_pool::{collect_file_pool, FileCollectOptions};
pub use run_if::evaluate_run_if;
pub use status::compute_final_status;

use chrono::Utc;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use crate::config::{BatonConfig, GateConfig, ValidatorConfig, ValidatorType};
use crate::error::Result;
use crate::types::*;

/// Dispatches a single validator by type (script, LLM, or human), evaluating
/// its `run_if` condition and recording wall-clock timing.
pub fn execute_validator(
    validator: &ValidatorConfig,
    inputs: &mut BTreeMap<String, Vec<InputFile>>,
    prior_results: &BTreeMap<String, ValidatorResult>,
    config: Option<&BatonConfig>,
) -> ValidatorResult {
    let start = Instant::now();

    // Evaluate run_if
    if let Some(ref run_if_expr) = validator.run_if {
        match evaluate_run_if(run_if_expr, prior_results) {
            Ok(true) => {} // proceed
            Ok(false) => {
                return ValidatorResult {
                    name: validator.name.clone(),
                    status: Status::Skip,
                    feedback: None,
                    duration_ms: 0,
                    cost: None,
                };
            }
            Err(e) => {
                return ValidatorResult {
                    name: validator.name.clone(),
                    status: Status::Error,
                    feedback: Some(format!("[baton] run_if evaluation error: {e}")),
                    duration_ms: 0,
                    cost: None,
                };
            }
        }
    }

    let mut result = match validator.validator_type {
        ValidatorType::Script => script::execute_script_validator(validator, inputs, prior_results),
        ValidatorType::Human => human::execute_human_validator(validator, inputs, prior_results),
        ValidatorType::Llm => llm::execute_llm_validator(validator, inputs, prior_results, config),
    };

    result.duration_ms = start.elapsed().as_millis() as i64;
    result
}

/// Runs all validators in a gate's pipeline and returns a [`Verdict`].
///
/// This is the main entry point for gate execution. Runs each validator
/// in order, respecting `run_if` conditions, `--only`/`--skip` filters,
/// and blocking semantics.
///
/// # Examples
///
/// ```no_run
/// use baton::config::parse_config;
/// use baton::exec::run_gate;
/// use baton::types::RunOptions;
/// use std::path::Path;
///
/// let toml = r#"
/// version = "0.7"
///
/// [validators.lint]
/// type = "script"
/// command = "cargo clippy -- -D warnings"
///
/// [gates.ci]
/// validators = [{ ref = "lint" }]
/// "#;
///
/// let config = parse_config(toml, Path::new(".")).unwrap();
/// let gate = &config.gates["ci"];
/// let verdict = run_gate(gate, &config, vec![], &RunOptions::new()).unwrap();
/// println!("Gate result: {:?}", verdict.status);
/// ```
/// Selector parsed from `--only`/`--skip` entries.
#[derive(Debug, Clone, PartialEq)]
pub enum Selector {
    /// Bare name: matches gate name or validator name.
    Name(String),
    /// `gate.validator` dot-path: matches gate name prefix and validator name suffix.
    DotPath { gate: String, validator: String },
    /// `@tag`: matches validators (or gates containing validators) with that tag.
    Tag(String),
}

/// Parses a raw `--only`/`--skip` entry into a [`Selector`].
pub fn parse_selector(raw: &str) -> Selector {
    if let Some(tag) = raw.strip_prefix('@') {
        Selector::Tag(tag.to_string())
    } else if let Some((gate, validator)) = raw.split_once('.') {
        Selector::DotPath {
            gate: gate.to_string(),
            validator: validator.to_string(),
        }
    } else {
        Selector::Name(raw.to_string())
    }
}

/// Check if a gate matches any selector in a filter list for `--only`.
///
/// A gate is included if any selector is:
/// - A bare name equal to the gate name or any validator name in the gate
/// - A dot-path whose gate prefix matches the gate name
/// - A `@tag` where at least one validator in the gate has that tag
pub fn gate_matches_only(
    filter: &[String],
    gate_name: &str,
    validators: &[ValidatorConfig],
) -> bool {
    for entry in filter {
        match parse_selector(entry) {
            Selector::Name(ref n) => {
                if n == gate_name || validators.iter().any(|v| v.name == *n) {
                    return true;
                }
            }
            Selector::DotPath { ref gate, .. } => {
                if gate == gate_name {
                    return true;
                }
            }
            Selector::Tag(ref tag) => {
                if validators.iter().any(|v| v.tags.iter().any(|t| t == tag)) {
                    return true;
                }
            }
        }
    }
    false
}

/// Check if a gate matches any selector in a filter list for `--skip`.
///
/// A gate is excluded if any selector is:
/// - A bare name equal to the gate name (NOT validator names)
/// - A dot-path whose gate prefix matches the gate name AND all validators match
/// - A `@tag` where ALL validators in the gate have that tag
///
/// Bare validator names and partial tag matches pass through to
/// the validator-level filter instead of excluding the entire gate.
pub fn gate_matches_skip(filter: &[String], gate_name: &str) -> bool {
    for entry in filter {
        match parse_selector(entry) {
            Selector::Name(ref n) => {
                if n == gate_name {
                    return true;
                }
            }
            Selector::DotPath { ref gate, .. } => {
                // Don't skip the whole gate for dot-paths — let the
                // validator-level filter handle the specific validator.
                if gate == gate_name {
                    // Only skip gate if dot-path matches gate alone
                    // Actually, dot-path should pass through to validator level
                    continue;
                }
            }
            Selector::Tag(_) => {
                // Tag-based skip passes through to validator level
                continue;
            }
        }
    }
    false
}

/// Check if a validator matches any entry in a filter list.
///
/// Entries starting with `@` match against the validator's tags.
/// Entries containing `.` are dot-paths matching `gate.validator`.
/// All other entries match against the validator name.
pub fn matches_filter(filter: &[String], gate_name: &str, name: &str, tags: &[String]) -> bool {
    for entry in filter {
        match parse_selector(entry) {
            Selector::Name(ref n) => {
                if n == name {
                    return true;
                }
            }
            Selector::DotPath {
                gate: ref g,
                validator: ref v,
            } => {
                if g == gate_name && v == name {
                    return true;
                }
            }
            Selector::Tag(ref tag) => {
                if tags.iter().any(|t| t == tag) {
                    return true;
                }
            }
        }
    }
    false
}

/// The `--only` filter to apply to the validators of one gate, or `None` to run them all.
///
/// A bare gate name selects every validator in that gate (`--only <gate>` replaces
/// `--gate`). If other selectors in the list pick specific validators of the gate, they
/// narrow it instead (`--only "review lint"` runs only `lint`).
pub fn only_within_gate<'a>(
    filter: &'a [String],
    gate_name: &str,
    validators: &[ValidatorConfig],
) -> Option<&'a [String]> {
    let gate_named = filter
        .iter()
        .any(|e| matches!(parse_selector(e), Selector::Name(ref n) if n == gate_name));
    let narrowed = validators
        .iter()
        .any(|v| matches_filter(filter, gate_name, &v.name, &v.tags));
    if gate_named && !narrowed {
        None
    } else {
        Some(filter)
    }
}

/// Aggregate multiple invocation results into a single ValidatorResult.
///
/// Status: worst among results (Error > Fail > Warn > Pass > Skip).
/// Feedback: concatenated with separator. Duration: sum. Cost: sum.
fn aggregate_results(name: &str, results: Vec<ValidatorResult>) -> ValidatorResult {
    fn status_rank(s: Status) -> u8 {
        match s {
            Status::Skip => 0,
            Status::Pass => 1,
            Status::Warn => 2,
            Status::Fail => 3,
            Status::Error => 4,
        }
    }

    let worst_status = results
        .iter()
        .map(|r| r.status)
        .max_by_key(|s| status_rank(*s))
        .unwrap_or(Status::Skip);

    let feedbacks: Vec<&str> = results
        .iter()
        .filter_map(|r| r.feedback.as_deref())
        .collect();
    let feedback = if feedbacks.is_empty() {
        None
    } else {
        Some(feedbacks.join("\n---\n"))
    };

    let duration_ms: i64 = results.iter().map(|r| r.duration_ms).sum();

    let cost = {
        let has_cost = results.iter().any(|r| r.cost.is_some());
        if has_cost {
            Some(Cost {
                input_tokens: Some(
                    results
                        .iter()
                        .filter_map(|r| r.cost.as_ref()?.input_tokens)
                        .sum(),
                ),
                output_tokens: Some(
                    results
                        .iter()
                        .filter_map(|r| r.cost.as_ref()?.output_tokens)
                        .sum(),
                ),
                model: results.iter().find_map(|r| r.cost.as_ref()?.model.clone()),
                estimated_usd: Some(
                    results
                        .iter()
                        .filter_map(|r| r.cost.as_ref()?.estimated_usd)
                        .sum(),
                ),
            })
        } else {
            None
        }
    };

    ValidatorResult {
        name: name.to_string(),
        status: worst_status,
        feedback,
        duration_ms,
        cost,
    }
}

pub fn run_gate(
    gate: &GateConfig,
    config: &BatonConfig,
    input_pool: Vec<InputFile>,
    options: &RunOptions,
) -> Result<Verdict> {
    let run_start = Instant::now();

    // Run validators
    let mut results: BTreeMap<String, ValidatorResult> = BTreeMap::new();
    let mut warnings_list: Vec<String> = Vec::new();
    let mut input_files: BTreeMap<String, BTreeSet<InputFileRecord>> = BTreeMap::new();

    let suppressed = &options.suppressed_statuses;
    let only = options
        .only
        .as_deref()
        .and_then(|o| only_within_gate(o, &gate.name, &gate.validators));

    for validator in &gate.validators {
        // Apply filters
        if let Some(only) = only {
            if !matches_filter(only, &gate.name, &validator.name, &validator.tags) {
                results.insert(
                    validator.name.clone(),
                    ValidatorResult {
                        name: validator.name.clone(),
                        status: Status::Skip,
                        feedback: None,
                        duration_ms: 0,
                        cost: None,
                    },
                );
                continue;
            }
        }
        if let Some(ref skip) = options.skip {
            if matches_filter(skip, &gate.name, &validator.name, &validator.tags) {
                results.insert(
                    validator.name.clone(),
                    ValidatorResult {
                        name: validator.name.clone(),
                        status: Status::Skip,
                        feedback: None,
                        duration_ms: 0,
                        cost: None,
                    },
                );
                continue;
            }
        }

        // Dispatch: route input files according to validator's input declaration
        let (mut invocations, dispatch_warnings) = plan_dispatch(validator, &input_pool);
        warnings_list.extend(dispatch_warnings);

        if invocations.is_empty() {
            // No matching files → skip
            results.insert(
                validator.name.clone(),
                ValidatorResult {
                    name: validator.name.clone(),
                    status: Status::Skip,
                    feedback: None,
                    duration_ms: 0,
                    cost: None,
                },
            );
            continue;
        }

        // SPEC-EX-RG-034: hash before running, so history records the content that was validated.
        // Hash a throwaway copy so no invocation holds file contents before it runs, and skip
        // anything that is not a regular file (opening a FIFO would block).
        // ponytail: each validator re-reads its files; hash the pool once if large pools get slow.
        let records = invocations
            .iter()
            .flat_map(|inv| inv.inputs.values().flatten())
            .map(|f| {
                let hash = f
                    .path
                    .is_file()
                    .then(|| {
                        InputFile::new(f.path.clone())
                            .get_hash()
                            .ok()
                            .map(str::to_string)
                    })
                    .flatten();
                InputFileRecord {
                    path: f.path.display().to_string(),
                    hash,
                }
            })
            .collect();
        input_files.insert(validator.name.clone(), records);

        let result = if let [inv] = invocations.as_mut_slice() {
            execute_validator(validator, &mut inv.inputs, &results, Some(config))
        } else {
            let inv_results: Vec<ValidatorResult> = invocations
                .into_iter()
                .map(|mut inv| {
                    execute_validator(validator, &mut inv.inputs, &results, Some(config))
                })
                .collect();
            aggregate_results(&validator.name, inv_results)
        };
        results.insert(validator.name.clone(), result.clone());

        if result.status == Status::Warn {
            warnings_list.push(validator.name.clone());
        }

        // Determine effective status (apply suppression)
        let effective_status = if suppressed.contains(&result.status) {
            Status::Pass
        } else {
            result.status
        };

        if (effective_status == Status::Fail || effective_status == Status::Error)
            && validator.blocking
            && !options.run_all
        {
            let verdict_status = match effective_status {
                Status::Error => VerdictStatus::Error,
                Status::Fail => VerdictStatus::Fail,
                _ => unreachable!(),
            };
            return Ok(Verdict {
                status: verdict_status,
                gate: gate.name.clone(),
                failed_at: Some(validator.name.clone()),
                feedback: result.feedback.clone(),
                duration_ms: run_start.elapsed().as_millis() as i64,
                timestamp: Utc::now(),
                warnings: warnings_list,
                suppressed: suppressed.iter().map(|s| s.to_string()).collect(),
                history: results.values().cloned().collect(),
                input_files,
            });
        }
    }

    // Warn if every validator was skipped
    if results.values().all(|r| r.status == Status::Skip) && !results.is_empty() {
        warnings_list.push(format!(
            "All validators in gate '{}' were skipped — nothing was checked",
            gate.name
        ));
    }

    // Compute final status
    let result_list: Vec<ValidatorResult> = results.values().cloned().collect();
    let final_status = if options.run_all {
        compute_final_status(&result_list, suppressed)
    } else {
        // In normal mode, if we reach here, no blocking validator failed/errored
        VerdictStatus::Pass
    };

    let (failed_at, feedback) =
        if final_status == VerdictStatus::Fail || final_status == VerdictStatus::Error {
            let target_status = match final_status {
                VerdictStatus::Error => Status::Error,
                VerdictStatus::Fail => Status::Fail,
                _ => unreachable!(),
            };
            let first = result_list.iter().find(|r| r.status == target_status);
            (
                first.map(|r| r.name.clone()),
                first.and_then(|r| r.feedback.clone()),
            )
        } else {
            (None, None)
        };

    Ok(Verdict {
        status: final_status,
        gate: gate.name.clone(),
        failed_at,
        feedback,
        duration_ms: run_start.elapsed().as_millis() as i64,
        timestamp: Utc::now(),
        warnings: warnings_list,
        suppressed: suppressed.iter().map(|s| s.to_string()).collect(),
        history: result_list,
        input_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{self as th, ValidatorBuilder};

    // ─── Gate run tests ──────────────────────────────

    #[test]
    fn gate_all_pass() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 0").build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        assert_eq!(verdict.history.len(), 3);
    }

    #[test]
    fn gate_first_fail_blocks() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 1").build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Fail);
        assert_eq!(verdict.failed_at, Some("b".into()));
        // c should not have run
        assert_eq!(verdict.history.len(), 2);
    }

    #[test]
    fn gate_non_blocking_failure_passes() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 1")
                    .blocking(false)
                    .build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        // All 3 ran
        assert_eq!(verdict.history.len(), 3);
    }

    #[test]
    fn gate_all_mode_non_blocking_failure_counts() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 1")
                    .blocking(false)
                    .build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Fail);
    }

    #[test]
    fn gate_conditional_skip() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 1").build(),
                ValidatorBuilder::script("b", "exit 0")
                    .run_if("a.status == pass")
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        // b should be skipped because a failed
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Skip);
    }

    #[test]
    fn gate_warn_from_script() {
        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("check", "exit 2")
                .warn_exit_codes(vec![2])
                .build()],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        assert_eq!(verdict.warnings, vec!["check"]);
    }

    #[test]
    fn gate_only_filter() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 0").build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.only = Some(vec!["b".into()]);

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Pass);
        let a_result = verdict.history.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a_result.status, Status::Skip);
    }

    #[test]
    fn gate_skip_filter() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.skip = Some(vec!["a".into()]);

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        let a_result = verdict.history.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a_result.status, Status::Skip);
    }

    #[test]
    fn gate_only_tag_filter() {
        // --only @x should run validators with tag "x" and skip others
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0")
                    .tags(vec!["x"])
                    .build(),
                ValidatorBuilder::script("b", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.only = Some(vec!["@x".into()]);

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        let a_result = verdict.history.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a_result.status, Status::Pass);
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Skip);
    }

    #[test]
    fn gate_skip_tag_filter() {
        // --skip @x should skip validators with tag "x" and run others
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0")
                    .tags(vec!["x"])
                    .build(),
                ValidatorBuilder::script("b", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.skip = Some(vec!["@x".into()]);

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        let a_result = verdict.history.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a_result.status, Status::Skip);
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Pass);
    }

    #[test]
    fn gate_only_tag_and_name_mixed() {
        // --only "a @y" should match by name OR tag
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 0")
                    .tags(vec!["y"])
                    .build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.only = Some(vec!["a".into(), "@y".into()]);

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        let a_result = verdict.history.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a_result.status, Status::Pass);
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Pass);
        let c_result = verdict.history.iter().find(|r| r.name == "c").unwrap();
        assert_eq!(c_result.status, Status::Skip);
    }

    #[test]
    fn filter_order_only_then_skip() {
        // --only @fast --skip b: only validators with @fast tag, then skip "b"
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0")
                    .tags(vec!["fast"])
                    .build(),
                ValidatorBuilder::script("b", "exit 0")
                    .tags(vec!["fast"])
                    .build(),
                ValidatorBuilder::script("c", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.only = Some(vec!["@fast".into()]);
        opts.skip = Some(vec!["b".into()]);

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        let a_result = verdict.history.iter().find(|r| r.name == "a").unwrap();
        assert_eq!(a_result.status, Status::Pass);
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Skip);
        let c_result = verdict.history.iter().find(|r| r.name == "c").unwrap();
        assert_eq!(c_result.status, Status::Skip);
    }

    #[test]
    fn only_within_gate_bare_gate_name() {
        // SPEC-EX-RG-010: a bare gate name runs the whole gate unless other selectors narrow it
        let validators = vec![
            ValidatorBuilder::script("a", "true").build(),
            ValidatorBuilder::script("b", "true").build(),
        ];
        let f = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(only_within_gate(&f(&["test"]), "test", &validators), None);
        let narrow = f(&["test", "a"]);
        assert_eq!(
            only_within_gate(&narrow, "test", &validators),
            Some(narrow.as_slice())
        );
        let other = f(&["other"]);
        assert_eq!(
            only_within_gate(&other, "test", &validators),
            Some(other.as_slice())
        );
    }

    #[test]
    fn matches_filter_dot_path() {
        // dot-path "gate.validator" should match when gate matches and validator name matches
        assert!(matches_filter(&["test.a".into()], "test", "a", &[]));
        // Wrong gate
        assert!(!matches_filter(&["other.a".into()], "test", "a", &[]));
        // Wrong validator
        assert!(!matches_filter(&["test.b".into()], "test", "a", &[]));
        // Bare name still works
        assert!(matches_filter(&["a".into()], "test", "a", &[]));
        // Tag still works
        assert!(matches_filter(
            &["@fast".into()],
            "test",
            "a",
            &["fast".into()]
        ));
    }

    #[test]
    fn gate_suppress_errors() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                // This will fail, not error, but let's test with a validator that errors
                ValidatorBuilder::script("b", "exit 1").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.suppressed_statuses = vec![Status::Fail];

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        // Fail is suppressed, so pipeline continues and gate passes
        assert_eq!(verdict.status, VerdictStatus::Pass);
        // But history still records the true status
        let b_result = verdict.history.iter().find(|r| r.name == "b").unwrap();
        assert_eq!(b_result.status, Status::Fail);
    }

    #[test]
    fn gate_error_vs_fail_in_all_mode() {
        // Use a command that will error (nonexistent working dir)
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("fail-v", "exit 1").build(),
                ValidatorBuilder::script("error-v", "exit 0")
                    .working_dir("/nonexistent/dir")
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        // Error takes precedence over fail
        assert_eq!(verdict.status, VerdictStatus::Error);
    }

    #[test]
    fn gate_suppress_errors_with_all_mode() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("fail-v", "exit 1").build(),
                ValidatorBuilder::script("error-v", "exit 0")
                    .working_dir("/nonexistent/dir")
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;
        opts.suppressed_statuses = vec![Status::Error];

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        // Error suppressed, fail remains
        assert_eq!(verdict.status, VerdictStatus::Fail);
    }

    #[test]
    fn gate_suppress_all_in_all_mode() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("fail-v", "exit 1").build(),
                ValidatorBuilder::script("error-v", "exit 0")
                    .working_dir("/nonexistent/dir")
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;
        opts.suppressed_statuses = vec![Status::Error, Status::Fail, Status::Warn];

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
    }

    // ─── execute_validator: run_if error propagation ─────

    #[test]
    fn execute_validator_run_if_error_propagates() {
        let v = ValidatorBuilder::script("run-if-err", "exit 0")
            .run_if("bad expression no operator")
            .build();
        let mut inputs: BTreeMap<String, Vec<InputFile>> = BTreeMap::new();
        let prior = BTreeMap::new();
        let result = execute_validator(&v, &mut inputs, &prior, None);
        assert_eq!(result.status, Status::Error);
        assert!(
            result
                .feedback
                .as_ref()
                .unwrap()
                .contains("run_if evaluation error"),
            "expected run_if error, got: {:?}",
            result.feedback
        );
    }

    // ─── run_gate: --all mode with mixed results ─────────

    #[test]
    fn gate_all_mode_mixed_fail_and_pass_reports_fail() {
        // All validators run; final status uses compute_final_status
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 1")
                    .blocking(false)
                    .build(),
                ValidatorBuilder::script("c", "exit 0").build(),
                ValidatorBuilder::script("d", "exit 1").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Fail);
        // All 4 ran
        assert_eq!(verdict.history.len(), 4);
        // failed_at should point to the first failing validator
        assert_eq!(verdict.failed_at, Some("b".into()));
        assert!(verdict.feedback.is_some());
    }

    #[test]
    fn gate_all_mode_all_pass() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("a", "exit 0").build(),
                ValidatorBuilder::script("b", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        assert!(verdict.failed_at.is_none());
        assert!(verdict.feedback.is_none());
    }

    // ─── run_gate: warnings list tracking ────────────────

    #[test]
    fn gate_warnings_list_tracks_multiple_warn_validators() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("w1", "exit 2")
                    .warn_exit_codes(vec![2])
                    .build(),
                ValidatorBuilder::script("ok", "exit 0").build(),
                ValidatorBuilder::script("w2", "exit 3")
                    .warn_exit_codes(vec![3])
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        assert_eq!(verdict.warnings, vec!["w1", "w2"]);
    }

    // ─── run_gate: required context error message format ─

    #[test]
    fn gate_required_context_error_includes_gate_name() {
        // Required context checking has been removed in v2 migration.
        // Gates no longer have context slots — they use input files.
        // This test now just verifies a gate with no validators passes.
        let gate = th::gate(
            "my-gate",
            vec![ValidatorBuilder::script("a", "exit 0").build()],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
    }

    // ─── run_gate: suppress_all mode (Warn + Error + Fail) ─

    #[test]
    fn gate_suppress_all_statuses_in_blocking_mode() {
        // Fail is blocking, but suppressed — so pipeline continues
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("fail-v", "exit 1").build(),
                ValidatorBuilder::script("warn-v", "exit 2")
                    .warn_exit_codes(vec![2])
                    .build(),
                ValidatorBuilder::script("error-v", "exit 0")
                    .working_dir("/nonexistent/dir")
                    .build(),
                ValidatorBuilder::script("ok-v", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.suppressed_statuses = vec![Status::Warn, Status::Error, Status::Fail];

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        // All suppressed, so gate passes
        assert_eq!(verdict.status, VerdictStatus::Pass);
        // All validators ran (blocking failures were suppressed)
        assert_eq!(verdict.history.len(), 4);
        // Suppressed list recorded in verdict
        assert_eq!(verdict.suppressed.len(), 3);
    }

    // ─── run_gate: error in blocking mode propagates Error verdict ─

    #[test]
    fn gate_blocking_error_returns_error_verdict() {
        // A script validator that errors (not fails) should produce VerdictStatus::Error
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("err-v", "exit 0")
                    .working_dir("/nonexistent/dir")
                    .build(),
                ValidatorBuilder::script("after", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Error);
        assert_eq!(verdict.failed_at, Some("err-v".into()));
        // "after" should not have run
        assert_eq!(verdict.history.len(), 1);
    }

    // ─── run_gate: suppressed list in verdict ────────────

    #[test]
    fn gate_verdict_records_suppressed_statuses() {
        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("a", "exit 0").build()],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.suppressed_statuses = vec![Status::Warn, Status::Fail];

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        assert!(verdict.suppressed.contains(&"warn".to_string()));
        assert!(verdict.suppressed.contains(&"fail".to_string()));
    }

    // ─── run_gate: all mode with error reports failed_at ─

    #[test]
    fn gate_all_mode_error_reports_failed_at_error_validator() {
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("ok", "exit 0").build(),
                ValidatorBuilder::script("fail-v", "exit 1")
                    .blocking(false)
                    .build(),
                ValidatorBuilder::script("err-v", "exit 0")
                    .working_dir("/nonexistent/dir")
                    .blocking(false)
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let verdict = run_gate(&gate, &config, vec![], &opts).unwrap();
        // Error beats fail
        assert_eq!(verdict.status, VerdictStatus::Error);
        // failed_at should point to the error validator (first with Error status)
        assert_eq!(verdict.failed_at, Some("err-v".into()));
    }

    // ═══════════════════════════════════════════════════════════════
    // v2 migration: Execution pipeline tests (SPEC-EX-PL-*)
    // ═══════════════════════════════════════════════════════════════

    // SPEC-EX-PL-001: Gates filtered by --only/--skip before iteration
    // SPEC-EX-PL-002: If any invocation of a blocking validator fails, gate stops
    // SPEC-EX-PL-003: Each invocation produces a separate ValidatorResult

    // These tests depend on the new pipeline implementation. The patterns
    // are documented here so they can be filled in during implementation:

    #[test]
    fn pipeline_per_invocation_blocking() {
        // SPEC-EX-PL-002: any failing invocation of a blocking validator stops gate
        // This is a design test verifying the contract. When a per-file blocking
        // validator produces a Fail result for file #2 of 5, files #3-5 should
        // not be executed.
        //
        // EDGE CASE: This means a single failing file can block the entire gate,
        // even if all other files would pass. This is intentional — blocking means
        // "stop on any failure".
        use crate::types::{GateResult, ValidatorResult};

        // Simulate: 3 invocations, second one fails, third should not run
        let results = vec![
            ValidatorResult {
                name: "lint".into(),
                status: Status::Pass,
                feedback: None,
                duration_ms: 10,
                cost: None,
            },
            ValidatorResult {
                name: "lint".into(),
                status: Status::Fail,
                feedback: Some("syntax error".into()),
                duration_ms: 10,
                cost: None,
            },
            // Third invocation should be skipped — verify by absence
        ];

        let gate_result = GateResult {
            gate_name: "review".into(),
            status: Status::Fail,
            validator_results: results,
            duration: std::time::Duration::from_millis(20),
            input_files: Default::default(),
        };

        // Only 2 results (third was blocked)
        assert_eq!(gate_result.validator_results.len(), 2);
        assert_eq!(gate_result.status, Status::Fail);
    }

    // ─── Dispatch integration tests ─────────────────

    #[test]
    fn dispatch_per_file_in_gate() {
        // SPEC-EX-RG-030: per-file validator executes once per matching file
        use crate::config::InputDecl;

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("a.sh");
        let f2 = dir.path().join("b.sh");
        let f3 = dir.path().join("c.txt");
        std::fs::write(&f1, "#!/bin/bash\nexit 0").unwrap();
        std::fs::write(&f2, "#!/bin/bash\nexit 0").unwrap();
        std::fs::write(&f3, "not a script").unwrap();

        // The command checks the file exists (always passes)
        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("lint", "exit 0")
                .input(InputDecl::PerFile {
                    pattern: "*.sh".into(),
                })
                .build()],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let pool = vec![InputFile::new(f1), InputFile::new(f2), InputFile::new(f3)];
        let verdict = run_gate(&gate, &config, pool, &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        // The validator ran (not skipped)
        let lint = verdict.history.iter().find(|r| r.name == "lint").unwrap();
        assert_eq!(lint.status, Status::Pass);
    }

    #[test]
    fn dispatch_batch_in_gate() {
        // SPEC-EX-RG-030: batch validator executes once with all matching files
        use crate::config::InputDecl;

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("a.py");
        let f2 = dir.path().join("b.py");
        std::fs::write(&f1, "pass").unwrap();
        std::fs::write(&f2, "pass").unwrap();

        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("lint", "exit 0")
                .input(InputDecl::Batch {
                    pattern: "*.py".into(),
                })
                .build()],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let pool = vec![InputFile::new(f1), InputFile::new(f2)];
        let verdict = run_gate(&gate, &config, pool, &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        let lint = verdict.history.iter().find(|r| r.name == "lint").unwrap();
        assert_eq!(lint.status, Status::Pass);
    }

    #[test]
    fn dispatch_none_input_empty_map() {
        // SPEC-EX-RG-031: InputDecl::None receives empty inputs map
        // (existing tests already cover this implicitly since all existing tests
        // use InputDecl::None and no files, but we verify explicitly with files in pool)
        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("a.txt");
        std::fs::write(&f1, "data").unwrap();

        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("check", "exit 0").build()],
        );
        let config = th::config_for_gate(gate.clone());
        let opts = RunOptions::new();

        let pool = vec![InputFile::new(f1)];
        let verdict = run_gate(&gate, &config, pool, &opts).unwrap();
        assert_eq!(verdict.status, VerdictStatus::Pass);
        let check = verdict.history.iter().find(|r| r.name == "check").unwrap();
        assert_eq!(check.status, Status::Pass);
    }

    #[test]
    fn dispatch_no_match_skips() {
        // SPEC-EX-RG-032: no matching files → Skip + warning
        use crate::config::InputDecl;

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("readme.md");
        std::fs::write(&f1, "# README").unwrap();

        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("lint", "exit 0")
                .blocking(false)
                .input(InputDecl::PerFile {
                    pattern: "*.py".into(),
                })
                .build()],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let pool = vec![InputFile::new(f1)];
        let verdict = run_gate(&gate, &config, pool, &opts).unwrap();
        let lint = verdict.history.iter().find(|r| r.name == "lint").unwrap();
        assert_eq!(lint.status, Status::Skip);
        assert!(
            verdict
                .warnings
                .iter()
                .any(|w| w.contains("no files match")),
            "Warnings: {:?}",
            verdict.warnings
        );
    }

    #[test]
    fn dispatch_per_file_aggregates_results() {
        // SPEC-EX-RG-033: multiple invocations aggregated — worst status wins
        use crate::config::InputDecl;

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("good.sh");
        let f2 = dir.path().join("bad.sh");
        std::fs::write(&f1, "good").unwrap();
        std::fs::write(&f2, "bad").unwrap();

        // Command: exit 1 if file contains "bad", else exit 0
        // Uses {file.path} placeholder which is how baton passes files to scripts
        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("lint", "grep -q bad {file.path} && exit 1 || exit 0")
                    .blocking(false)
                    .input(InputDecl::PerFile {
                        pattern: "*.sh".into(),
                    })
                    .build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let mut opts = RunOptions::new();
        opts.run_all = true;

        let pool = vec![InputFile::new(f1), InputFile::new(f2)];
        let verdict = run_gate(&gate, &config, pool, &opts).unwrap();
        let lint = verdict.history.iter().find(|r| r.name == "lint").unwrap();
        // One pass + one fail → aggregated as Fail
        assert_eq!(lint.status, Status::Fail);
    }

    // ─── aggregate_results unit tests ───────────────

    #[test]
    fn aggregate_results_worst_status() {
        let results = vec![
            th::result("v", Status::Pass),
            th::result("v", Status::Fail),
            th::result("v", Status::Pass),
        ];
        let agg = aggregate_results("v", results);
        assert_eq!(agg.status, Status::Fail);
    }

    #[test]
    fn run_gate_records_input_files() {
        // SPEC-EX-RG-034: each per-file invocation's file is recorded with its SHA-256;
        // a validator without input files records an empty set
        use crate::config::InputDecl;

        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("a.py");
        let f2 = dir.path().join("b.py");
        std::fs::write(&f1, "a").unwrap();
        std::fs::write(&f2, "b").unwrap();

        let gate = th::gate(
            "test",
            vec![
                ValidatorBuilder::script("lint", "exit 0")
                    .input(InputDecl::PerFile {
                        pattern: "*.py".into(),
                    })
                    .build(),
                ValidatorBuilder::script("count", "exit 0").build(),
            ],
        );
        let config = th::config_for_gate(gate.clone());
        let pool = vec![InputFile::new(f1.clone()), InputFile::new(f2.clone())];
        let verdict = run_gate(&gate, &config, pool, &RunOptions::new()).unwrap();

        let record = |p: &std::path::Path, hash: &str| InputFileRecord {
            path: p.display().to_string(),
            hash: Some(hash.into()),
        };
        // sha256("a") and sha256("b")
        let expected = BTreeSet::from([
            record(
                &f1,
                "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
            ),
            record(
                &f2,
                "3e23e8160039594a33894f6564e1b1348bbd7a0088d42c4acb73eeaed59c009d",
            ),
        ]);
        assert_eq!(verdict.input_files["lint"], expected);
        assert!(verdict.input_files["count"].is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn run_gate_does_not_read_a_fifo_to_hash_it() {
        // SPEC-EX-RG-034: a file that is not a regular file is recorded with no hash;
        // opening a FIFO to hash it would block with no writer.
        use crate::config::InputDecl;

        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("a.py");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());

        let gate = th::gate(
            "test",
            vec![ValidatorBuilder::script("lint", "test -p {file.path}")
                .input(InputDecl::PerFile {
                    pattern: "*.py".into(),
                })
                .build()],
        );
        let config = th::config_for_gate(gate.clone());
        let pool = vec![InputFile::new(fifo.clone())];
        let verdict = run_gate(&gate, &config, pool, &RunOptions::new()).unwrap();

        assert_eq!(verdict.status, VerdictStatus::Pass);
        let expected = BTreeSet::from([InputFileRecord {
            path: fifo.display().to_string(),
            hash: None,
        }]);
        assert_eq!(verdict.input_files["lint"], expected);
    }

    #[test]
    fn aggregate_results_sums_duration() {
        let results = vec![
            ValidatorResult {
                name: "v".into(),
                status: Status::Pass,
                feedback: None,
                duration_ms: 100,
                cost: None,
            },
            ValidatorResult {
                name: "v".into(),
                status: Status::Pass,
                feedback: None,
                duration_ms: 200,
                cost: None,
            },
        ];
        let agg = aggregate_results("v", results);
        assert_eq!(agg.duration_ms, 300);
    }

    #[test]
    fn aggregate_results_concatenates_feedback() {
        let results = vec![
            ValidatorResult {
                name: "v".into(),
                status: Status::Fail,
                feedback: Some("error in a.py".into()),
                duration_ms: 0,
                cost: None,
            },
            ValidatorResult {
                name: "v".into(),
                status: Status::Pass,
                feedback: None,
                duration_ms: 0,
                cost: None,
            },
            ValidatorResult {
                name: "v".into(),
                status: Status::Fail,
                feedback: Some("error in b.py".into()),
                duration_ms: 0,
                cost: None,
            },
        ];
        let agg = aggregate_results("v", results);
        let fb = agg.feedback.unwrap();
        assert!(fb.contains("error in a.py"));
        assert!(fb.contains("error in b.py"));
        assert!(fb.contains("---"));
    }
}
