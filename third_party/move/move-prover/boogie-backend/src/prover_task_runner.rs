// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Bounded execution of prover tasks, including racing multiple solver seeds.

use crate::{
    boogie_wrapper::{untagged_failures, UNTAGGED_ERROR},
    options::BoogieOptions,
    process_group::ProcessGroupChild,
    split_outcomes::{
        classify_printed_failures, has_printed_failure, PrintedFailure, PrintedKind, ProgramLines,
        ReportFile, SplitProcedures, SplitReport,
    },
    timeout_analysis::{
        analyze_selected_seed, boogie_output_has_timeout, prover_log_pattern, RawTimeoutAnalysis,
    },
};
use async_trait::async_trait;
use futures::{stream::FuturesUnordered, StreamExt};
use log::debug;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    process::{Output, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    process::Command,
    sync::{Notify, Semaphore},
    time::timeout_at,
};

const MAX_PERMITS: usize = usize::MAX >> 4;

/// What the result of one instance means for the race.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Does not end the race.
    Undecided,
    /// Does not end the race, but holds a refutation: if no instance ends the race, the
    /// latest such result is returned rather than a later one.
    Refutation,
    /// The task could not be run at all. Ends the race, but a refutation found before it is
    /// returned instead.
    FailedToRun,
    /// Ends the race.
    Decided,
    /// Ends the race and holds a refutation.
    DecidedRefutation,
}

impl Verdict {
    pub fn ends_race(self) -> bool {
        matches!(
            self,
            Self::FailedToRun | Self::Decided | Self::DecidedRefutation
        )
    }

    /// Whether the result is kept when the hard timeout ends the race or its post-processing.
    pub fn holds_refutation(self) -> bool {
        matches!(self, Self::Refutation | Self::DecidedRefutation)
    }
}

#[async_trait]
pub trait ProverTask {
    type TaskResult: Send + 'static;
    type TaskId: Send + Copy + 'static;

    /// Initialize the task runner given the number of instances.
    fn init(&mut self, num_instances: usize) -> Vec<Self::TaskId>;

    /// Run the task with `task_id` under the shared child-process limit.
    async fn run(&mut self, task_id: Self::TaskId, sem: Arc<Semaphore>) -> Self::TaskResult;

    /// Returns what the task result means for the race.
    fn verdict(&self, task_result: &Self::TaskResult) -> Verdict;

    /// Whether a result that holds a refutation also shows a counterexample. A saved refutation
    /// that does is not replaced by a later one that does not.
    fn shows_counterexample(&self, _task_result: &Self::TaskResult) -> bool {
        false
    }

    /// Wait for the primary result even if another instance finishes first.
    fn prefer_primary(&self) -> bool {
        false
    }

    /// Delay fallback instances until this duration has elapsed. `None` starts
    /// every instance immediately when execution is not sequential.
    fn retry_delay(&self) -> Option<Duration> {
        None
    }

    /// Wait before launching a fallback instance. The default applies the
    /// configured delay from the time the task is scheduled.
    async fn wait_for_retry(&mut self, index: usize) {
        if index > 0 {
            if let Some(delay) = self.retry_delay() {
                tokio::time::sleep(delay).await;
            }
        }
    }

    /// Returns a task result used for representing a hard timeout.
    fn make_timeout(&self) -> (Self::TaskId, Self::TaskResult);

    /// Post-process the result selected by the task race, in place. Implementations can
    /// acquire the same process semaphore for bounded follow-up work. If the hard timeout
    /// ends it, the selected result is kept as it is.
    async fn postprocess(
        &mut self,
        _task_id: Self::TaskId,
        _task_result: &mut Self::TaskResult,
        _sem: Arc<Semaphore>,
    ) {
    }
}

pub struct ProverTaskRunner();

impl ProverTaskRunner {
    /// Run seed instances for one prover task and return the first successful
    /// result. If all instances fail, return the latest result that holds a
    /// refutation, or else the last result.
    pub fn run_tasks<T>(
        task: T,
        num_instances: usize,
        sequential: bool,
        hard_timeout_secs: u64,
    ) -> (T::TaskId, T::TaskResult)
    where
        T: ProverTask + Clone + Send + 'static,
    {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(Self::run_tasks_async(
            task,
            num_instances,
            sequential,
            hard_timeout_secs,
            Arc::new(Semaphore::new(MAX_PERMITS)),
        ))
    }

    /// Produce and consume independent prover tasks under one global child-process limit.
    /// At most `process_limit` tasks and their metadata are retained at once.
    pub fn run_task_pipeline<T, M, E, P, C>(
        task_count: usize,
        num_instances: usize,
        sequential: bool,
        hard_timeout_secs: u64,
        process_limit: usize,
        mut produce: P,
        mut consume: C,
    ) -> Result<(), E>
    where
        T: ProverTask + Clone + Send + Sync + 'static,
        P: FnMut(usize) -> Result<(T, M), E>,
        C: FnMut(usize, M, T::TaskId, T::TaskResult, Duration) -> Result<(), E>,
    {
        // Process futures run on a dedicated runtime worker so synchronous BPL
        // generation on this thread cannot starve their deadlines.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let process_limit = process_limit.max(1);
        let process_sem = Arc::new(Semaphore::new(process_limit));
        rt.block_on(async {
            let mut next_index = 0;
            let mut pending: FuturesUnordered<
                tokio::task::JoinHandle<(usize, T::TaskId, T::TaskResult, Duration)>,
            > = FuturesUnordered::new();
            let mut metadata_by_index = BTreeMap::new();
            loop {
                while next_index < task_count && pending.len() < process_limit {
                    let index = next_index;
                    let (task, metadata) = match produce(index) {
                        Ok(produced) => produced,
                        Err(err) => {
                            for handle in pending.iter() {
                                handle.abort();
                            }
                            return Err(err);
                        },
                    };
                    metadata_by_index.insert(index, metadata);
                    let process_sem = process_sem.clone();
                    pending.push(tokio::spawn(async move {
                        let start = Instant::now();
                        let (task_id, result) = Self::run_tasks_async(
                            task,
                            num_instances,
                            sequential,
                            hard_timeout_secs,
                            process_sem,
                        )
                        .await;
                        (index, task_id, result, start.elapsed())
                    }));
                    next_index += 1;
                }
                let Some(completed) = pending.next().await else {
                    break;
                };
                let (index, task_id, result, duration) =
                    completed.expect("prover task execution panicked");
                let metadata = metadata_by_index
                    .remove(&index)
                    .expect("missing prover task metadata");
                if let Err(err) = consume(index, metadata, task_id, result, duration) {
                    for handle in pending.iter() {
                        handle.abort();
                    }
                    return Err(err);
                }
            }
            Ok(())
        })
    }

    async fn run_tasks_async<T>(
        mut task: T,
        num_instances: usize,
        sequential: bool,
        hard_timeout_secs: u64,
        process_sem: Arc<Semaphore>,
    ) -> (T::TaskId, T::TaskResult)
    where
        T: ProverTask + Clone + Send + 'static,
    {
        let task_ids = task.init(num_instances);
        let prefer_primary = task.prefer_primary();
        let race_task = task.clone();
        let race_sem = process_sem.clone();
        // The latest failed result that holds a refutation. It is kept outside the race, so a
        // hard timeout that ends the race does not lose it either.
        let refutation: Arc<std::sync::Mutex<Option<(T::TaskId, T::TaskResult)>>> =
            Arc::new(std::sync::Mutex::new(None));
        let race_refutation = refutation.clone();
        let race = async move {
            // Keeps a failed result if it holds a refutation; otherwise hands it back. A later
            // refutation replaces a saved one unless only the saved one shows a counterexample.
            let keep = |task_id: T::TaskId, result: T::TaskResult, verdict: Verdict| {
                if verdict.holds_refutation() {
                    let mut saved = race_refutation.lock().unwrap();
                    let keep_saved = saved.as_ref().is_some_and(|(_, kept)| {
                        race_task.shows_counterexample(kept)
                            && !race_task.shows_counterexample(&result)
                    });
                    if !keep_saved {
                        *saved = Some((task_id, result));
                    }
                    return None;
                }
                Some((task_id, result))
            };
            // The result when no instance succeeded: the latest refutation, else the last one.
            let settle = |last: Option<(T::TaskId, T::TaskResult)>| {
                race_refutation
                    .lock()
                    .unwrap()
                    .take()
                    .or(last)
                    .expect("a prover task must initialize at least one instance")
            };
            // The result that ends the race: a failure to run gives way to a saved refutation.
            // A decided run does not: a failed check is not final (the solver can report a
            // condition it could not decide as failed), and a later seed's proof is sound.
            let decide = |selected: (T::TaskId, T::TaskResult)| {
                if race_task.verdict(&selected.1) == Verdict::FailedToRun {
                    if let Some(refutation) = race_refutation.lock().unwrap().take() {
                        debug!("an instance failed to run; keeping the refutation found before");
                        return refutation;
                    }
                }
                selected
            };
            if sequential {
                let mut last_result = None;
                for task_id in task_ids {
                    let mut cloned_task = race_task.clone();
                    let result = cloned_task.run(task_id, race_sem.clone()).await;
                    let verdict = race_task.verdict(&result);
                    if verdict.ends_race() {
                        return decide((task_id, result));
                    }
                    last_result = keep(task_id, result, verdict).or(last_result);
                    debug!("previous instance failed, trying the next worker...");
                }
                return settle(last_result);
            }

            let mut pending = FuturesUnordered::new();
            for (index, task_id) in task_ids.into_iter().enumerate() {
                let mut cloned_task = race_task.clone();
                let process_sem = race_sem.clone();
                pending.push(async move {
                    cloned_task.wait_for_retry(index).await;
                    let result = cloned_task.run(task_id, process_sem).await;
                    (index, task_id, result)
                });
            }
            let mut remaining = pending.len();
            let mut primary_failed = false;
            let mut fallback_success = None;
            while let Some((index, task_id, result)) = pending.next().await {
                remaining = remaining.saturating_sub(1);
                let verdict = race_task.verdict(&result);
                let success = verdict.ends_race();
                if success && (!prefer_primary || index == 0 || primary_failed) {
                    return decide((task_id, result));
                }
                if success {
                    // A fallback succeeded before the primary failed.
                    fallback_success.get_or_insert((task_id, result));
                    if remaining == 0 {
                        return decide(fallback_success.expect("successful fallback"));
                    }
                    continue;
                }
                let failed = keep(task_id, result, verdict);
                if prefer_primary && index == 0 {
                    primary_failed = true;
                    if let Some(fallback) = fallback_success.take() {
                        return decide(fallback);
                    }
                }
                if remaining == 0 {
                    return match fallback_success.take() {
                        Some(fallback) => decide(fallback),
                        None => settle(failed),
                    };
                }
                debug!("previous instance failed, waiting for another worker to report...");
            }
            unreachable!("a prover task must initialize at least one instance")
        };

        let deadline = (hard_timeout_secs != 0)
            .then(|| tokio::time::Instant::now() + Duration::from_secs(hard_timeout_secs));
        let (task_id, mut task_result) = match deadline {
            None => race.await,
            Some(deadline) => match timeout_at(deadline, race).await {
                Ok(selected) => selected,
                Err(_) => {
                    debug!(
                        "prover task exceeded hard timeout of {}s",
                        hard_timeout_secs
                    );
                    return refutation
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap_or_else(|| task.make_timeout());
                },
            },
        };
        // Follow-up work on the selected result is bounded by what is left of the hard
        // timeout. When that runs out, a refutation is kept without it; any other result
        // becomes the hard timeout, as for a task without refutations.
        let postprocess = task.postprocess(task_id, &mut task_result, process_sem.clone());
        match deadline {
            None => postprocess.await,
            Some(deadline) => {
                if timeout_at(deadline, postprocess).await.is_err() {
                    if !task.verdict(&task_result).holds_refutation() {
                        debug!(
                            "prover task exceeded hard timeout of {}s",
                            hard_timeout_secs
                        );
                        return task.make_timeout();
                    }
                    debug!("post-processing exceeded the hard timeout; keeping the refutation");
                }
            },
        }
        (task_id, task_result)
    }
}

#[derive(Debug, Clone)]
pub struct RunBoogieWithSeeds {
    pub options: BoogieOptions,
    pub boogie_file: String,
    pub prefer_primary: bool,
    /// Process deadline after acquiring the global process permit. Zero means
    /// no per-process deadline.
    pub process_timeout_secs: u64,
    /// Actual solver soft timeout for this verification root.
    pub vc_timeout_secs: usize,
    /// Absolute deadline for all seeds of this job.
    pub process_deadline: Option<Instant>,
    /// Delay before starting a fallback seed for the implicit retry policy.
    pub seed_handoff_after: Option<Duration>,
    /// Signals that the primary process has acquired a process slot.
    pub primary_started: Arc<Notify>,
    /// The procedures of `boogie_file` that Boogie checks one assertion at a time. Only if
    /// there are any, Boogie writes its XML report.
    pub(crate) split_procedures: SplitProcedures,
}

#[derive(Debug)]
pub struct BoogieTaskOutput {
    pub output: Output,
    pub(crate) timeout_analysis: Vec<RawTimeoutAnalysis>,
    /// The outcomes of the split procedures, if there are any.
    pub(crate) split_report: Option<SplitReport>,
    /// The failures Boogie printed, each classified once, for the race and the diagnostics.
    /// `None` without split procedures, or if `boogie_file` could not be read.
    pub(crate) printed: Option<Vec<PrintedFailure>>,
    /// Where in the standard output Boogie printed an untagged failure that is the echo of a
    /// timed-out or undecided check of a split procedure (`UntaggedFailure::is_echo`).
    untagged_echoes: BTreeSet<usize>,
}

impl BoogieTaskOutput {
    /// The output of a run, with the failures Boogie printed classified against the report and
    /// the text of `boogie_file`. The file is read only when Boogie printed a failure.
    pub(crate) fn new(
        output: Output,
        split_report: Option<SplitReport>,
        boogie_file: &str,
    ) -> Self {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let has_untagged = UNTAGGED_ERROR.is_match(&stdout);
        let program = split_report
            .as_ref()
            .filter(|_| has_printed_failure(&stdout) || has_untagged)
            .and_then(|_| std::fs::read_to_string(boogie_file).ok());
        let printed = split_report.as_ref().and_then(|report| {
            if !has_printed_failure(&stdout) {
                return Some(vec![]);
            }
            Some(classify_printed_failures(
                report,
                program.as_ref()?,
                &stdout,
            ))
        });
        let untagged_echoes = match (&split_report, &program) {
            (Some(report), Some(program)) if has_untagged => {
                let lines = ProgramLines::new(program);
                UNTAGGED_ERROR
                    .find_iter(&stdout)
                    .zip(untagged_failures(&stdout))
                    .filter(|(_, failure)| {
                        failure.is_echo(report, failure.procedure(report, &lines))
                    })
                    .map(|(found, _)| found.start())
                    .collect()
            },
            _ => BTreeSet::new(),
        };
        Self {
            output,
            timeout_analysis: vec![],
            split_report,
            printed,
            untagged_echoes,
        }
    }

    fn classified_failures(&self) -> impl Iterator<Item = &PrintedFailure> {
        self.printed.iter().flatten()
    }

    /// Whether the run has split procedures and a failed check of one, or a printed failure
    /// that is not the failure Boogie prints for a timed-out check, in any procedure.
    fn split_refutation(&self) -> bool {
        self.split_report
            .as_ref()
            .is_some_and(SplitReport::has_failed_check)
            || self.printed_counterexample()
    }

    /// Whether Boogie printed a failure that is not the failure of a timed-out check.
    fn printed_counterexample(&self) -> bool {
        self.classified_failures().any(|failure| {
            !failure.is_expected_to_fail() && matches!(failure.kind, PrintedKind::Counterexample)
        })
    }

    /// Whether a check of a split procedure, or the procedure, ran out of time or resources
    /// or was undecided. Boogie's standard output can show this as a failed assertion or not
    /// at all.
    fn has_inconclusive_split_outcome(&self) -> bool {
        self.split_report
            .as_ref()
            .is_some_and(SplitReport::has_inconclusive_outcome)
    }
}

#[async_trait]
impl ProverTask for RunBoogieWithSeeds {
    type TaskId = usize;
    type TaskResult = std::io::Result<BoogieTaskOutput>;

    fn init(&mut self, num_instances: usize) -> Vec<Self::TaskId> {
        // If we are running only one Boogie instance, use the default random seed.
        if num_instances == 1 {
            return vec![self.options.random_seed];
        }
        // Keep retries reproducible across runs.
        (0..num_instances)
            .map(|offset| self.options.random_seed.wrapping_add(offset))
            .collect()
    }

    async fn run(&mut self, task_id: Self::TaskId, sem: Arc<Semaphore>) -> Self::TaskResult {
        let _guard = sem.acquire().await;
        if task_id == self.options.random_seed {
            // Wake delayed fallback seeds even when the package deadline has
            // already expired. They then observe the same deadline and finish
            // instead of waiting forever for a primary process that will not run.
            self.primary_started.notify_one();
        } else if let Some(delay) = self.seed_handoff_after {
            log::info!(
                "primary Boogie seed used {:.1}s; starting fallback seed {}",
                delay.as_secs_f64(),
                task_id
            );
        }
        if self
            .process_deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            return Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
        }
        // The report file is created by this run before Boogie starts, and the verdict is read
        // only from it.
        let report_file = if self.split_procedures.is_empty() {
            None
        } else {
            ReportFile::create(&self.boogie_file, task_id, self.options.keep_artifacts)
        };
        let args = self
            .get_boogie_command(task_id, report_file.as_ref().map(|file| file.path.as_str()))
            .map_err(std::io::Error::other)?;
        debug!("running Boogie command with seed {}", task_id);
        // Abandoning this future (deadline, lost seed race) kills Boogie's
        // whole process group, solver included.
        let mut command = Command::new(&args[0]);
        command
            .args(&args[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let process = async move {
            ProcessGroupChild::spawn(&mut command)?
                .wait_with_output()
                .await
        };
        let timeout_deadline = self
            .process_deadline
            .map(tokio::time::Instant::from_std)
            .into_iter()
            .chain((self.process_timeout_secs != 0).then(|| {
                tokio::time::Instant::now() + Duration::from_secs(self.process_timeout_secs)
            }))
            .min();
        if let Some(deadline) = timeout_deadline {
            timeout_at(deadline, process)
                .await
                .unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut)))
        } else {
            process.await
        }
        .map(|output| {
            let split_report = report_file
                .as_ref()
                .map(|file| file.read(self.split_procedures.clone()));
            BoogieTaskOutput::new(output, split_report, &self.boogie_file)
        })
    }

    /// A refutation exists only in runs with split procedures that Boogie completed: a failed
    /// check of one, or a printed failure that is not the failure Boogie prints for a timed-out
    /// check. The report of a run that did not complete may be partial. A refutation beside a
    /// timeout does not decide the race, as on a run without split procedures: the solver can
    /// report a condition it could not decide as failed, even with a model, and a later seed's
    /// proof is sound. It is kept, so a later timeout or failure to run does not replace it.
    fn verdict(&self, task_result: &Self::TaskResult) -> Verdict {
        match task_result {
            Ok(res) => {
                let completed = res.output.status.success();
                let decided = completed && {
                    let output = String::from_utf8_lossy(&res.output.stdout);
                    self.contains_compilation_error(&output, &res.untagged_echoes)
                        || !self.contains_timeout(&output) && !res.has_inconclusive_split_outcome()
                };
                match (decided, completed && res.split_refutation()) {
                    (true, true) => Verdict::DecidedRefutation,
                    (true, false) => Verdict::Decided,
                    (false, true) => Verdict::Refutation,
                    (false, false) => Verdict::Undecided,
                }
            },
            // Infrastructure failures terminate the race, but a timed-out seed
            // leaves another deterministic seed a chance to complete.
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => Verdict::Undecided,
            Err(_) => Verdict::FailedToRun,
        }
    }

    fn shows_counterexample(&self, task_result: &Self::TaskResult) -> bool {
        task_result
            .as_ref()
            .is_ok_and(BoogieTaskOutput::printed_counterexample)
    }

    fn prefer_primary(&self) -> bool {
        self.prefer_primary
    }

    fn retry_delay(&self) -> Option<Duration> {
        self.seed_handoff_after
    }

    async fn wait_for_retry(&mut self, index: usize) {
        if index > 0 {
            if let Some(delay) = self.seed_handoff_after {
                self.primary_started.notified().await;
                tokio::time::sleep(delay).await;
            }
        }
    }

    fn make_timeout(&self) -> (Self::TaskId, Self::TaskResult) {
        (0, Err(std::io::Error::from(std::io::ErrorKind::TimedOut)))
    }

    async fn postprocess(
        &mut self,
        task_id: Self::TaskId,
        task_result: &mut Self::TaskResult,
        sem: Arc<Semaphore>,
    ) {
        if !self.options.timeout_analysis || self.options.stable_test_output {
            return;
        }
        let Ok(result) = task_result.as_mut() else {
            return;
        };
        let output = String::from_utf8_lossy(&result.output.stdout);
        if !boogie_output_has_timeout(&output) && !result.has_inconclusive_split_outcome() {
            return;
        }
        match self.options.effective_z3_exe() {
            Ok(z3_exe) => {
                result.timeout_analysis = analyze_selected_seed(
                    &z3_exe,
                    &self.boogie_file,
                    task_id,
                    self.vc_timeout_secs,
                    self.process_deadline,
                    self.options.keep_artifacts,
                    sem,
                )
                .await;
            },
            Err(err) => {
                log::debug!("timeout analysis is unavailable: {}", err);
                result.timeout_analysis = vec![RawTimeoutAnalysis::unavailable(
                    "the configured solver cannot be replayed with Z3",
                )];
            },
        }
    }
}

impl RunBoogieWithSeeds {
    /// Returns command line to call boogie, writing the XML report to `report` if given.
    pub fn get_boogie_command(
        &mut self,
        seed: usize,
        report: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        self.options
            .boogie_flags
            .push(format!("-proverOpt:O:smt.random_seed={}", seed));
        if let Some(report) = report {
            self.options.boogie_flags.push(format!("-xml:{}", report));
        }
        let prover_log = self
            .options
            .timeout_analysis
            .then(|| prover_log_pattern(&self.boogie_file, seed));
        self.options
            .get_boogie_command_with_prover_log(&self.boogie_file, prover_log.as_deref())
    }

    /// Returns whether the output string contains any Boogie compilation errors, other than the
    /// lines at `untagged_echoes`: the failures Boogie prints for timed-out or undecided checks
    /// of split procedures, which the split report decides (`BoogieTaskOutput::new`). Both
    /// patterns match from the start of a line, so a line is found at the same offset.
    fn contains_compilation_error(&self, output: &str, untagged_echoes: &BTreeSet<usize>) -> bool {
        let regex =
            Regex::new(r"(?m)^.*\((?P<line>\d+),(?P<col>\d+)\).*(Error:|error:).*$").unwrap();
        regex
            .find_iter(output)
            .any(|found| !untagged_echoes.contains(&found.start()))
    }

    /// Returns whether the output string contains any Boogie timeouts/inconclusiveness.
    fn contains_timeout(&self, output: &str) -> bool {
        let regex =
            Regex::new(r"(?m)^.*\((?P<line>\d+),(?P<col>\d+)\).*Verification.*(inconclusive|out of resource|timed out).*$")
                .unwrap();
        regex.is_match(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    #[derive(Clone)]
    struct TestTask {
        job: usize,
        active: Arc<AtomicUsize>,
        max_active: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ProverTask for TestTask {
        type TaskId = usize;
        type TaskResult = usize;

        fn init(&mut self, _num_instances: usize) -> Vec<Self::TaskId> {
            vec![0]
        }

        async fn run(&mut self, _task_id: Self::TaskId, sem: Arc<Semaphore>) -> Self::TaskResult {
            let _permit = sem.acquire().await.expect("semaphore closed");
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis((20 - self.job) as u64)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            self.job
        }

        fn verdict(&self, _task_result: &Self::TaskResult) -> Verdict {
            Verdict::Decided
        }

        fn make_timeout(&self) -> (Self::TaskId, Self::TaskResult) {
            (0, usize::MAX)
        }

        async fn postprocess(
            &mut self,
            _task_id: Self::TaskId,
            _task_result: &mut Self::TaskResult,
            sem: Arc<Semaphore>,
        ) {
            let _permit = sem.acquire().await.expect("semaphore closed");
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(2)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn pipeline_bounds_retained_metadata() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let retained = Arc::new(AtomicUsize::new(0));
        let max_retained = Arc::new(AtomicUsize::new(0));
        let consumed = Arc::new(AtomicUsize::new(0));
        let result = ProverTaskRunner::run_task_pipeline(
            20,
            1,
            false,
            0,
            3,
            {
                let active = active.clone();
                let max_active = max_active.clone();
                let retained = retained.clone();
                let max_retained = max_retained.clone();
                move |job| {
                    let count = retained.fetch_add(1, Ordering::SeqCst) + 1;
                    max_retained.fetch_max(count, Ordering::SeqCst);
                    Ok::<_, ()>((
                        TestTask {
                            job,
                            active: active.clone(),
                            max_active: max_active.clone(),
                        },
                        job,
                    ))
                }
            },
            {
                let retained = retained.clone();
                let consumed = consumed.clone();
                move |index, metadata, _task_id, task_result, _duration| {
                    assert_eq!(index, metadata);
                    assert_eq!(metadata, task_result);
                    retained.fetch_sub(1, Ordering::SeqCst);
                    consumed.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ()>(())
                }
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(consumed.load(Ordering::SeqCst), 20);
        assert_eq!(retained.load(Ordering::SeqCst), 0);
        assert_eq!(max_retained.load(Ordering::SeqCst), 3);
        assert_eq!(max_active.load(Ordering::SeqCst), 3);
    }

    #[derive(Clone)]
    struct DeadlineTask {
        job: usize,
        started: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ProverTask for DeadlineTask {
        type TaskId = usize;
        type TaskResult = usize;

        fn init(&mut self, _num_instances: usize) -> Vec<Self::TaskId> {
            vec![0]
        }

        async fn run(&mut self, _task_id: usize, sem: Arc<Semaphore>) -> usize {
            let _permit = sem.acquire().await.expect("semaphore closed");
            if self.job == 0 {
                self.started.store(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            self.job
        }

        fn verdict(&self, _task_result: &usize) -> Verdict {
            Verdict::Decided
        }

        fn make_timeout(&self) -> (usize, usize) {
            (0, usize::MAX)
        }
    }

    #[test]
    fn pipeline_generation_does_not_starve_task_deadline() {
        let started = Arc::new(AtomicUsize::new(0));
        let results = Arc::new(Mutex::new(BTreeMap::new()));
        ProverTaskRunner::run_task_pipeline(
            2,
            1,
            false,
            1,
            2,
            {
                let started = started.clone();
                move |job| {
                    if job == 1 {
                        let wait_start = Instant::now();
                        while started.load(Ordering::SeqCst) == 0 {
                            assert!(wait_start.elapsed() < Duration::from_secs(1));
                            std::thread::yield_now();
                        }
                        std::thread::sleep(Duration::from_millis(1_200));
                    }
                    Ok::<_, ()>((
                        DeadlineTask {
                            job,
                            started: started.clone(),
                        },
                        (),
                    ))
                }
            },
            {
                let results = results.clone();
                move |index, (), _task_id, result, _duration| {
                    results.lock().unwrap().insert(index, result);
                    Ok::<_, ()>(())
                }
            },
        )
        .unwrap();
        assert_eq!(results.lock().unwrap().get(&0), Some(&usize::MAX));
    }

    #[test]
    fn seed_retries_are_deterministic() {
        let options = BoogieOptions {
            random_seed: 7,
            ..Default::default()
        };
        let mut task = RunBoogieWithSeeds {
            options,
            boogie_file: "test.bpl".to_string(),
            prefer_primary: false,
            process_timeout_secs: 0,
            vc_timeout_secs: 40,
            process_deadline: None,
            seed_handoff_after: None,
            primary_started: Arc::new(Notify::new()),
            split_procedures: SplitProcedures::new(),
        };
        assert_eq!(task.init(3), vec![7, 8, 9]);
    }

    #[test]
    fn delayed_seed_waits_for_primary_process_start() {
        let task = RunBoogieWithSeeds {
            options: BoogieOptions::default(),
            boogie_file: "test.bpl".to_string(),
            prefer_primary: false,
            process_timeout_secs: 0,
            vc_timeout_secs: 40,
            process_deadline: None,
            seed_handoff_after: Some(Duration::from_millis(20)),
            primary_started: Arc::new(Notify::new()),
            split_procedures: SplitProcedures::new(),
        };
        let started = task.primary_started.clone();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async move {
                let mut fallback = task;
                let wait = fallback.wait_for_retry(1);
                tokio::pin!(wait);
                assert!(tokio::time::timeout(Duration::from_millis(5), &mut wait)
                    .await
                    .is_err());

                let now = Instant::now();
                started.notify_one();
                wait.await;
                assert!(now.elapsed() >= Duration::from_millis(10));
            });
    }

    #[derive(Clone)]
    struct PreferenceTask(bool);

    #[async_trait]
    impl ProverTask for PreferenceTask {
        type TaskId = usize;
        type TaskResult = usize;

        fn init(&mut self, _num_instances: usize) -> Vec<Self::TaskId> {
            vec![0, 1]
        }

        async fn run(&mut self, task_id: usize, sem: Arc<Semaphore>) -> usize {
            let _permit = sem.acquire().await.expect("semaphore closed");
            tokio::time::sleep(Duration::from_millis(if task_id == 0 { 20 } else { 1 })).await;
            task_id
        }

        fn verdict(&self, _result: &usize) -> Verdict {
            Verdict::Decided
        }

        fn prefer_primary(&self) -> bool {
            self.0
        }

        fn make_timeout(&self) -> (usize, usize) {
            (0, usize::MAX)
        }
    }

    #[test]
    fn primary_result_can_be_preferred() {
        assert_eq!(
            ProverTaskRunner::run_tasks(PreferenceTask(true), 2, false, 0).1,
            0
        );
        assert_eq!(
            ProverTaskRunner::run_tasks(PreferenceTask(false), 2, false, 0).1,
            1
        );
    }

    #[derive(Clone)]
    struct HedgedRetryTask(Arc<Mutex<Vec<usize>>>);

    #[async_trait]
    impl ProverTask for HedgedRetryTask {
        type TaskId = usize;
        type TaskResult = usize;

        fn init(&mut self, _num_instances: usize) -> Vec<Self::TaskId> {
            vec![0, 1]
        }

        async fn run(&mut self, task_id: usize, sem: Arc<Semaphore>) -> usize {
            let _permit = sem.acquire().await.expect("semaphore closed");
            self.0.lock().unwrap().push(task_id);
            tokio::time::sleep(Duration::from_millis(if task_id == 0 { 100 } else { 1 })).await;
            task_id
        }

        fn verdict(&self, _result: &usize) -> Verdict {
            Verdict::Decided
        }

        fn retry_delay(&self) -> Option<Duration> {
            Some(Duration::from_millis(10))
        }

        fn make_timeout(&self) -> (usize, usize) {
            (0, usize::MAX)
        }
    }

    #[test]
    fn hedged_retry_starts_after_delay() {
        let attempts = Arc::new(Mutex::new(vec![]));
        let task = HedgedRetryTask(attempts.clone());
        assert_eq!(ProverTaskRunner::run_tasks(task, 2, false, 0).1, 1);
        assert_eq!(*attempts.lock().unwrap(), vec![0, 1]);
    }

    #[derive(Clone)]
    struct SequentialRetryTask {
        primary_succeeds: bool,
        attempts: Arc<Mutex<Vec<usize>>>,
    }

    #[async_trait]
    impl ProverTask for SequentialRetryTask {
        type TaskId = usize;
        type TaskResult = usize;

        fn init(&mut self, _num_instances: usize) -> Vec<Self::TaskId> {
            vec![0, 1]
        }

        async fn run(&mut self, task_id: usize, _sem: Arc<Semaphore>) -> usize {
            self.attempts.lock().unwrap().push(task_id);
            task_id
        }

        fn verdict(&self, result: &usize) -> Verdict {
            if self.primary_succeeds || *result == 1 {
                Verdict::Decided
            } else {
                Verdict::Undecided
            }
        }

        fn make_timeout(&self) -> (usize, usize) {
            (0, usize::MAX)
        }
    }

    #[test]
    fn sequential_retry_runs_only_after_primary_failure() {
        let attempts = Arc::new(Mutex::new(vec![]));
        let success = SequentialRetryTask {
            primary_succeeds: true,
            attempts: attempts.clone(),
        };
        assert_eq!(ProverTaskRunner::run_tasks(success, 2, true, 0).1, 0);
        assert_eq!(*attempts.lock().unwrap(), vec![0]);

        attempts.lock().unwrap().clear();
        let failure = SequentialRetryTask {
            primary_succeeds: false,
            attempts: attempts.clone(),
        };
        assert_eq!(ProverTaskRunner::run_tasks(failure, 2, true, 0).1, 1);
        assert_eq!(*attempts.lock().unwrap(), vec![0, 1]);
    }

    #[test]
    fn a_process_timeout_does_not_win_a_seed_race() {
        let task = RunBoogieWithSeeds {
            options: BoogieOptions::default(),
            boogie_file: "test.bpl".to_string(),
            prefer_primary: false,
            process_timeout_secs: 1,
            vc_timeout_secs: 40,
            process_deadline: None,
            seed_handoff_after: None,
            primary_started: Arc::new(Notify::new()),
            split_procedures: SplitProcedures::new(),
        };
        assert_eq!(
            task.verdict(&Err(std::io::Error::from(std::io::ErrorKind::TimedOut))),
            Verdict::Undecided
        );
        assert_eq!(
            task.verdict(&Err(std::io::Error::other("cannot start Boogie"))),
            Verdict::FailedToRun
        );
    }

    fn boogie_task(split_procedures: SplitProcedures) -> RunBoogieWithSeeds {
        RunBoogieWithSeeds {
            options: BoogieOptions {
                boogie_exe: "boogie".to_string(),
                timeout_analysis: false,
                ..Default::default()
            },
            boogie_file: "/tmp/out.bpl".to_string(),
            prefer_primary: false,
            process_timeout_secs: 0,
            vc_timeout_secs: 40,
            process_deadline: None,
            seed_handoff_after: None,
            primary_started: Arc::new(Notify::new()),
            split_procedures,
        }
    }

    #[test]
    fn the_report_is_requested_only_at_a_given_path() {
        use crate::split_outcomes::tests::procs;
        let command = boogie_task(SplitProcedures::new())
            .get_boogie_command(1, None)
            .unwrap();
        assert!(!command.iter().any(|arg| arg.starts_with("-xml")));
        let report = "/tmp/out.bpl.7-0.seed3.xml";
        let command = boogie_task(procs(&["p"]))
            .get_boogie_command(3, Some(report))
            .unwrap();
        assert!(command.contains(&format!("-xml:{}", report)));
    }

    #[cfg(unix)]
    #[test]
    fn an_inconclusive_split_outcome_is_not_a_success() {
        use crate::split_outcomes::{CheckOutcome, ProcedureOutcome};
        let result = |check: CheckOutcome, procedure: ProcedureOutcome| {
            program_task(vec![(3, check)], procedure).1(
                "Boogie program verifier finished with 1 error\n",
            )
        };
        let task = program_task(vec![], ProcedureOutcome::Errors).0;
        use CheckOutcome::*;
        let ends_race = |result| task.verdict(&result).ends_race();
        assert!(!ends_race(result(OutOfResources, ProcedureOutcome::Errors)));
        assert!(!ends_race(result(
            Inconclusive,
            ProcedureOutcome::Inconclusive
        )));
        assert!(!ends_race(result(Valid, ProcedureOutcome::OutOfResources)));
        assert!(ends_race(result(Invalid, ProcedureOutcome::Errors)));
        assert!(ends_race(result(Valid, ProcedureOutcome::Correct)));
    }

    /// A program with a split procedure `p` (assertions with tags A, B and A on lines 3, 4
    /// and 5) and a procedure `q` that is not split (an assertion with tag A on line 10).
    const COUNTEREXAMPLE_PROGRAM: &str = "procedure {:timeLimit 3} p() returns ()\n{\n    \
        assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} a;\n    \
        assert {:msg \"assert_failed(1,4,5): post-condition does not hold\"} b;\n    \
        assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} c;\n}\n\n\
        procedure {:timeLimit 3} q() returns ()\n{\n    \
        assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} a;\n}\n";

    /// A printed failure, without a model, with tag A or B, found at a Boogie line.
    fn printed_failure(tag: &str, line: u32) -> String {
        let args = if tag == "A" { "1,2,3" } else { "1,4,5" };
        format!(
            "assert_failed({}): post-condition does not hold\nExecution trace:\n    \
             out.bpl({},3): anon0\n",
            args, line
        )
    }

    /// As `printed_failure`, followed by a model.
    fn printed_failure_with_model(tag: &str, line: u32) -> String {
        printed_failure(tag, line) + "*** MODEL\n*** END_MODEL\n"
    }

    /// The task over `COUNTEREXAMPLE_PROGRAM`, where `p` is split and has the given checks
    /// (the line of the assertion and the outcome) and procedure outcome, and a result with
    /// the given output.
    #[cfg(unix)]
    fn program_task(
        checks: Vec<(u32, crate::split_outcomes::CheckOutcome)>,
        procedure: crate::split_outcomes::ProcedureOutcome,
    ) -> (
        RunBoogieWithSeeds,
        impl Fn(&str) -> std::io::Result<BoogieTaskOutput> + Send + Sync + 'static,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out.bpl").to_string_lossy().to_string();
        std::fs::write(&file, COUNTEREXAMPLE_PROGRAM).unwrap();
        let result = move |stdout: &str| {
            let _keep = &dir;
            Ok(program_result(&checks, procedure, stdout, &file))
        };
        (
            boogie_task(crate::split_outcomes::tests::procs(&["p"])),
            result,
        )
    }

    /// A result whose output is `stdout`, with a report of the split procedure `p` with the
    /// given checks and procedure outcome, over the Boogie file `file`.
    #[cfg(unix)]
    fn program_result(
        checks: &[(u32, crate::split_outcomes::CheckOutcome)],
        procedure: crate::split_outcomes::ProcedureOutcome,
        stdout: &str,
        file: &str,
    ) -> BoogieTaskOutput {
        use crate::split_outcomes::{tests::procs, ProcedureReport, SplitCheck};
        use std::os::unix::process::ExitStatusExt;
        let output = Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: vec![],
        };
        let report = SplitReport {
            procedures: procs(&["p"]),
            outcomes: Some(BTreeMap::from([("p".to_string(), ProcedureReport {
                checks: checks
                    .iter()
                    .map(|(line, outcome)| SplitCheck {
                        assertions: vec![(*line, 5)],
                        outcome: *outcome,
                    })
                    .collect(),
                outcome: procedure,
            })])),
        };
        BoogieTaskOutput::new(output, Some(report), file)
    }

    #[cfg(unix)]
    #[test]
    fn the_boogie_file_is_read_for_printed_failures() {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        // A failure printed in `q`, which is not split, beside a timed-out check of `p`.
        let checks = [(3, OutOfResources)];
        let in_q = printed_failure("A", 8);
        // With the Boogie file, the failure is placed in `q` and refutes.
        let (task, result) = program_task(checks.to_vec(), ProcedureOutcome::OutOfResources);
        assert!(task.verdict(&result(&in_q)).holds_refutation());
        // Without it, the failure cannot be placed: only a failed check of the report refutes.
        let missing = "/nonexistent-dir/out.bpl";
        let without =
            |checks: &[_], procedure| Ok(program_result(checks, procedure, &in_q, missing));
        let verdict = task.verdict(&without(&checks, ProcedureOutcome::OutOfResources));
        assert!(!verdict.holds_refutation());
        assert!(!verdict.ends_race());
        assert!(task
            .verdict(&without(
                &[(3, Invalid), (4, OutOfResources)],
                ProcedureOutcome::Errors
            ))
            .holds_refutation());
    }

    #[cfg(unix)]
    #[test]
    fn a_printed_counterexample_beside_a_split_timeout_is_a_refutation() {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        let (task, result) = program_task(
            vec![(3, Invalid), (4, OutOfResources)],
            ProcedureOutcome::Errors,
        );
        // A failure of the failed check is kept but does not end the race, with or without a
        // model, as on a run without split procedures.
        let verdict = |out: &str| task.verdict(&result(out));
        assert_eq!(verdict(&printed_failure("A", 2)), Verdict::Refutation);
        assert_eq!(
            verdict(&printed_failure_with_model("A", 2)),
            Verdict::Refutation
        );
        // Without the timeout, it decides.
        let (task, result) = program_task(vec![(3, Invalid)], ProcedureOutcome::Errors);
        assert_eq!(
            task.verdict(&result(&printed_failure_with_model("A", 2))),
            Verdict::DecidedRefutation
        );
    }

    /// A counterexample with a model beside a timeout gives way to a later seed's proof.
    #[cfg(unix)]
    #[test]
    fn a_later_proof_wins_over_a_counterexample_beside_a_timeout() {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        let (task, result) = program_task(
            vec![(3, Invalid), (5, OutOfResources)],
            ProcedureOutcome::Errors,
        );
        let (_, valid) = program_task(vec![(3, Valid), (5, Valid)], ProcedureOutcome::Correct);
        let seeds = Seeds {
            task,
            result: Arc::new(result),
            result2: Some(Arc::new(valid)),
            seed1_output: printed_failure_with_model("A", 2),
            seed2_output: Some(Ok(
                "Boogie program verifier finished with 1 verified, 0 errors\n".to_string(),
            )),
            seed2_millis: 50,
        };
        let (seed, _) = ProverTaskRunner::run_tasks(seeds, 2, false, 0);
        assert_eq!(seed, 2);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_untagged_echo_of_a_timed_out_split_check_leaves_the_race_open() {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        // An untagged failure at the condition on line 3 of `p`, found in `p` (trace on line 2)
        // or in `q`, which is not split (trace on line 9), with or without a model.
        let untagged = |trace_line: u32, model: bool| {
            format!(
                "out.bpl(3,5): Error: this assertion could not be proved\n\
                 Execution trace:\n    out.bpl({},5): anon0\n{}",
                trace_line,
                if model {
                    "*** MODEL\n*** END_MODEL\n"
                } else {
                    ""
                }
            )
        };
        let (task, timed_out) =
            program_task(vec![(3, OutOfResources)], ProcedureOutcome::OutOfResources);
        let ends_race = |out: &str| task.verdict(&timed_out(out)).ends_race();
        // The echo of the timed-out check: the report decides, the race goes on.
        let verdict = task.verdict(&timed_out(&untagged(2, false)));
        assert!(!verdict.ends_race());
        assert!(!verdict.holds_refutation());
        // With a model, or found in `q`, it is not that echo and decides, as before.
        assert!(ends_race(&untagged(2, true)));
        assert!(ends_race(&untagged(9, true)));
        assert!(ends_race(&untagged(9, false)));
        // A failed check at that condition: the failure decides.
        let (task, failed) = program_task(vec![(3, Invalid)], ProcedureOutcome::Errors);
        assert!(task.verdict(&failed(&untagged(2, true))).ends_race());
        // Without the Boogie file the failure cannot be placed, and decides, as before.
        let without = |out: &str| {
            Ok(program_result(
                &[(3, OutOfResources)],
                ProcedureOutcome::OutOfResources,
                out,
                "/nonexistent-dir/out.bpl",
            ))
        };
        assert!(task.verdict(&without(&untagged(2, false))).ends_race());
        // An error that rejects the program decides, also when it has the echo's position and a
        // trace in `p`.
        assert!(ends_race("out.bpl(3,5): Error: undeclared identifier: x\n"));
        assert!(ends_race(
            "out.bpl(3,5): Error: undeclared identifier: x\nExecution trace:\n    out.bpl(2,5): anon0\n"
        ));
    }

    /// Seed 1 returns the given output over a result where the check of tag A on line 3
    /// failed and the one on line 5 (also tag A) ran out of time; seed 2 ends after
    /// `seed2_millis` with its output over the same result or with an error, or else running
    /// out of time.
    #[cfg(unix)]
    #[derive(Clone)]
    struct Seeds {
        task: RunBoogieWithSeeds,
        result: Arc<dyn Fn(&str) -> std::io::Result<BoogieTaskOutput> + Send + Sync>,
        /// The result seed 2's output is read over, if not `result`'s.
        result2: Option<Arc<dyn Fn(&str) -> std::io::Result<BoogieTaskOutput> + Send + Sync>>,
        seed1_output: String,
        seed2_output: Option<Result<String, std::io::ErrorKind>>,
        seed2_millis: u64,
    }

    #[cfg(unix)]
    #[async_trait]
    impl ProverTask for Seeds {
        type TaskId = usize;
        type TaskResult = std::io::Result<BoogieTaskOutput>;

        fn init(&mut self, num_instances: usize) -> Vec<usize> {
            (1..=num_instances).collect()
        }

        async fn run(&mut self, task_id: usize, _sem: Arc<Semaphore>) -> Self::TaskResult {
            if task_id == 1 {
                (self.result)(&self.seed1_output)
            } else {
                tokio::time::sleep(Duration::from_millis(self.seed2_millis)).await;
                match &self.seed2_output {
                    Some(Ok(output)) => self.result2.as_ref().unwrap_or(&self.result)(output),
                    Some(Err(kind)) => Err(std::io::Error::from(*kind)),
                    None => Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
                }
            }
        }

        fn verdict(&self, task_result: &Self::TaskResult) -> Verdict {
            self.task.verdict(task_result)
        }

        fn shows_counterexample(&self, task_result: &Self::TaskResult) -> bool {
            self.task.shows_counterexample(task_result)
        }

        fn make_timeout(&self) -> (usize, Self::TaskResult) {
            (0, Err(std::io::Error::from(std::io::ErrorKind::TimedOut)))
        }
    }

    /// Races `Seeds` with the given outputs and hard timeout, where `p`'s check on line 3
    /// failed and the one on line 5 ran out of time; returns the selected seed and the Boogie
    /// output of its result, if any.
    #[cfg(unix)]
    fn race_seeds(
        seed1_output: String,
        seed2_output: Option<Result<String, std::io::ErrorKind>>,
        seed2_millis: u64,
        hard_timeout_secs: u64,
    ) -> (usize, Option<String>) {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        let (task, result) = program_task(
            vec![(3, Invalid), (5, OutOfResources)],
            ProcedureOutcome::Errors,
        );
        let seeds = Seeds {
            task,
            result: Arc::new(result),
            result2: None,
            seed1_output,
            seed2_output,
            seed2_millis,
        };
        let (seed, output) = ProverTaskRunner::run_tasks(seeds, 2, false, hard_timeout_secs);
        let stdout = output
            .ok()
            .map(|output| String::from_utf8_lossy(&output.output.stdout).to_string());
        (seed, stdout)
    }

    /// A counterexample of seed 1 beside a timeout is kept when seed 2 runs out of time.
    #[cfg(unix)]
    #[test]
    fn a_later_seed_timeout_does_not_replace_a_counterexample() {
        let (seed, output) = race_seeds(printed_failure_with_model("A", 2), None, 50, 0);
        assert_eq!((seed, output.is_some()), (1, true));
    }

    /// A failed check that does not decide the race still wins over a later seed that runs
    /// out of time, also when the hard timeout ends the race before that seed ends.
    #[cfg(unix)]
    #[test]
    fn a_refutation_is_kept_when_no_seed_succeeds() {
        let (seed, output) = race_seeds(printed_failure("A", 2), None, 50, 0);
        assert_eq!((seed, output.is_some()), (1, true));
        let (seed, output) = race_seeds(printed_failure("A", 2), None, 10_000, 1);
        assert_eq!((seed, output.is_some()), (1, true));
    }

    /// A saved refutation with a counterexample is not replaced by a later one without.
    #[cfg(unix)]
    #[test]
    fn a_counterexample_is_not_replaced_by_a_refutation_without_one() {
        let (seed, output) = race_seeds(
            printed_failure_with_model("A", 2),
            Some(Ok(
                "Boogie program verifier finished with 1 error\n".to_string()
            )),
            50,
            0,
        );
        assert_eq!(seed, 1);
        assert!(output.unwrap().contains("*** MODEL"));
    }

    /// Of two seeds that both hold a refutation and do not decide the race, the later one is
    /// returned: here only it printed the failure, with its trace (model printing off).
    #[cfg(unix)]
    #[test]
    fn the_latest_refutation_is_returned() {
        let (seed, output) = race_seeds(
            "Boogie program verifier finished with 1 error\n".to_string(),
            Some(Ok(printed_failure("A", 2))),
            50,
            0,
        );
        assert_eq!(seed, 2);
        assert!(output.unwrap().contains("Execution trace:"));
    }

    /// In a file with a split procedure `p` that only timed out and a procedure `q` that is not
    /// split, a failure Boogie printed for `q` is a refutation: a later seed that runs out of
    /// time does not replace it.
    #[cfg(unix)]
    #[test]
    fn a_failure_of_a_procedure_that_is_not_split_is_kept_in_the_race() {
        use crate::split_outcomes::{CheckOutcome, ProcedureOutcome};
        let (task, result) = program_task(
            vec![(4, CheckOutcome::OutOfResources)],
            ProcedureOutcome::Errors,
        );
        // Line 9 is in `q`; tag B is that of `p`'s timed-out check on line 4.
        let in_q = printed_failure("A", 9);
        assert_eq!(task.verdict(&result(&in_q)), Verdict::Refutation);
        // The failure Boogie prints for the timed-out check itself is no refutation.
        assert!(!task
            .verdict(&result(&printed_failure("B", 2)))
            .holds_refutation());
        let seeds = Seeds {
            task,
            result: Arc::new(result),
            result2: None,
            seed1_output: in_q,
            seed2_output: None,
            seed2_millis: 50,
        };
        let (seed, output) = ProverTaskRunner::run_tasks(seeds, 2, false, 0);
        assert_eq!(seed, 1);
        assert!(output.is_ok());
    }

    /// A failed check that does not decide the race gives way to a later seed that proves every
    /// check: the solver can report a condition it could not decide as failed, and the proof
    /// is sound.
    #[cfg(unix)]
    #[test]
    fn a_later_proof_wins_over_a_refutation_that_does_not_decide() {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        let (task, result) = program_task(
            vec![(3, Invalid), (5, OutOfResources)],
            ProcedureOutcome::Errors,
        );
        let (_, valid) = program_task(vec![(3, Valid), (5, Valid)], ProcedureOutcome::Correct);
        let verified = "Boogie program verifier finished with 1 verified, 0 errors\n".to_string();
        assert_eq!(task.verdict(&valid(&verified)), Verdict::Decided);
        let seeds = Seeds {
            task,
            result: Arc::new(result),
            result2: Some(Arc::new(valid)),
            seed1_output: printed_failure("A", 2),
            seed2_output: Some(Ok(verified)),
            seed2_millis: 50,
        };
        let (seed, _) = ProverTaskRunner::run_tasks(seeds, 2, false, 0);
        assert_eq!(seed, 2);
    }

    /// The report of a run that did not complete may be partial: its failed check is no
    /// refutation.
    #[cfg(unix)]
    #[test]
    fn a_run_that_did_not_complete_holds_no_refutation() {
        use crate::split_outcomes::{CheckOutcome::*, ProcedureOutcome};
        use std::os::unix::process::ExitStatusExt;
        let (task, result) = program_task(
            vec![(3, Invalid), (5, OutOfResources)],
            ProcedureOutcome::Errors,
        );
        // Completed, the failed check is a refutation.
        assert_eq!(
            task.verdict(&result(&printed_failure("A", 2))),
            Verdict::Refutation
        );
        // Killed by a signal, it is not.
        let mut killed = result(&printed_failure("A", 2)).unwrap();
        killed.output.status = std::process::ExitStatus::from_raw(9);
        assert_eq!(task.verdict(&Ok(killed)), Verdict::Undecided);
    }

    /// A seed that fails to run ends the race, but a refutation found before it is returned.
    #[cfg(unix)]
    #[test]
    fn a_failure_to_run_does_not_replace_a_refutation() {
        let (seed, output) = race_seeds(
            printed_failure("A", 2),
            Some(Err(std::io::ErrorKind::NotFound)),
            50,
            0,
        );
        assert_eq!(seed, 1);
        assert!(output.unwrap().contains("Execution trace:"));
    }

    /// Follow-up work that outlasts the hard timeout keeps the selected result if it holds a
    /// refutation; any other result becomes the hard timeout.
    #[test]
    fn slow_postprocessing_keeps_only_a_refutation() {
        #[derive(Clone)]
        struct Slow(bool);
        #[async_trait]
        impl ProverTask for Slow {
            type TaskId = usize;
            type TaskResult = usize;

            fn init(&mut self, _num_instances: usize) -> Vec<usize> {
                vec![1]
            }

            async fn run(&mut self, _task_id: usize, _sem: Arc<Semaphore>) -> usize {
                42
            }

            fn verdict(&self, _task_result: &usize) -> Verdict {
                if self.0 {
                    Verdict::DecidedRefutation
                } else {
                    Verdict::Decided
                }
            }

            fn make_timeout(&self) -> (usize, usize) {
                (0, 0)
            }

            async fn postprocess(
                &mut self,
                _task_id: usize,
                task_result: &mut usize,
                _sem: Arc<Semaphore>,
            ) {
                tokio::time::sleep(Duration::from_secs(10)).await;
                *task_result = 7;
            }
        }
        assert_eq!(
            ProverTaskRunner::run_tasks(Slow(true), 1, false, 1),
            (1, 42)
        );
        assert_eq!(
            ProverTaskRunner::run_tasks(Slow(false), 1, false, 1),
            (0, 0)
        );
    }

    #[test]
    fn package_deadline_prevents_late_seed() {
        let mut task = RunBoogieWithSeeds {
            options: BoogieOptions::default(),
            boogie_file: "test.bpl".to_string(),
            prefer_primary: false,
            process_timeout_secs: 60,
            vc_timeout_secs: 40,
            process_deadline: Some(Instant::now() - Duration::from_secs(1)),
            seed_handoff_after: None,
            primary_started: Arc::new(Notify::new()),
            split_procedures: SplitProcedures::new(),
        };
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(task.run(0, Arc::new(Semaphore::new(1))));
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn expired_primary_wakes_delayed_fallback() {
        let task = RunBoogieWithSeeds {
            options: BoogieOptions::default(),
            boogie_file: "test.bpl".to_string(),
            prefer_primary: false,
            process_timeout_secs: 60,
            vc_timeout_secs: 40,
            process_deadline: Some(Instant::now() - Duration::from_secs(1)),
            seed_handoff_after: Some(Duration::from_millis(1)),
            primary_started: Arc::new(Notify::new()),
            split_procedures: SplitProcedures::new(),
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async move {
                let mut primary = task.clone();
                assert_eq!(
                    primary
                        .run(primary.options.random_seed, Arc::new(Semaphore::new(1)))
                        .await
                        .unwrap_err()
                        .kind(),
                    std::io::ErrorKind::TimedOut
                );
                let mut fallback = task;
                assert!(tokio::time::timeout(
                    Duration::from_millis(50),
                    fallback.wait_for_retry(1)
                )
                .await
                .is_ok());
            });
    }
}
