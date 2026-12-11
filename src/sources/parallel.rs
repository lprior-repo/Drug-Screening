//! A bounded group of scoped workers. The coordinator stages each completed
//! job in deterministic index order as soon as contiguous work arrives and
//! drains the group before returning.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
};

use crate::error::{Error, Result};

use super::{collect::Collector, transport::Provider};

type Completed<R> = (usize, Collector<'static>, Result<R>);

struct PanicStopGuard<'a> {
    stop: &'a AtomicBool,
}

impl Drop for PanicStopGuard<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.stop.store(true, Ordering::Release);
        }
    }
}

pub(super) fn collect<T: Send, R: Send>(
    provider: &mut Provider,
    collector: &mut Collector,
    workers: usize,
    max_attempts: u32,
    jobs: impl Iterator<Item = T> + Send,
    fetch: impl Fn(T, &mut Provider, &mut Collector) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    if workers == 0 {
        return Err(Error::Invalid(
            "parallel worker count must be at least 1".into(),
        ));
    }
    if provider.synthetic() {
        return jobs.map(|job| fetch(job, provider, collector)).collect();
    }

    let worker_providers = (0..workers)
        .filter_map(|_| provider.worker())
        .collect::<Vec<_>>();
    if worker_providers.is_empty() {
        return Err(Error::Invalid("provider produced zero live workers".into()));
    }
    let jobs = Mutex::new(jobs.enumerate());
    let stop = AtomicBool::new(false);
    let (send, receive) = mpsc::sync_channel(worker_providers.len());
    thread::scope(|scope| {
        let handles = worker_providers
            .into_iter()
            .map(|provider| {
                let send = send.clone();
                let (jobs, stop, fetch) = (&jobs, &stop, &fetch);
                thread::Builder::new().spawn_scoped(scope, move || {
                    capture_jobs(provider, max_attempts, jobs, stop, send, fetch)
                })
            })
            .collect::<Vec<_>>();
        if handles.iter().any(std::io::Result::is_err) {
            stop.store(true, Ordering::Release);
        }
        drop(send);

        let mut next_index: usize = 0;
        let mut pending: BTreeMap<usize, (Collector<'static>, R)> = BTreeMap::new();
        let mut failed_evidence: BTreeMap<usize, Collector<'static>> = BTreeMap::new();
        let mut results: Vec<R> = Vec::new();
        let mut failure: Option<Error> = None;

        for (index, evidence, result) in receive {
            match result {
                Ok(value) => {
                    if failure.is_none() {
                        pending.insert(index, (evidence, value));
                        while let Some((ready_evidence, ready_value)) = pending.remove(&next_index)
                        {
                            if let Err(err) = collector.merge(ready_evidence) {
                                stop.store(true, Ordering::Release);
                                failure = Some(err);
                                break;
                            }
                            results.push(ready_value);
                            next_index = next_index.saturating_add(1);
                        }
                    } else {
                        failed_evidence.insert(index, evidence);
                    }
                }
                Err(error) => {
                    stop.store(true, Ordering::Release);
                    if failure.is_none() {
                        failure = Some(error);
                    }
                    failed_evidence.insert(index, evidence);
                }
            }
        }

        let failure = handles.into_iter().fold(failure, |failure, handle| {
            failure.or(join(handle).and_then(|result| result).err())
        });
        if let Some(error) = failure {
            while let Some((ready_evidence, _)) = pending.remove(&next_index) {
                if collector.merge(ready_evidence).is_err() {
                    break;
                }
                next_index = next_index.saturating_add(1);
            }
            failed_evidence.extend(
                std::mem::take(&mut pending)
                    .into_iter()
                    .map(|(index, (evidence, _))| (index, evidence)),
            );
            for (_, evidence) in failed_evidence {
                if collector.merge(evidence).is_err() {
                    break;
                }
            }
            return Err(error);
        }
        for (_, (ready_evidence, ready_value)) in pending {
            collector.merge(ready_evidence)?;
            results.push(ready_value);
        }
        Ok(results)
    })
}

fn capture_jobs<T, R>(
    mut provider: Provider,
    max_attempts: u32,
    jobs: &Mutex<impl Iterator<Item = (usize, T)>>,
    stop: &AtomicBool,
    send: SyncSender<Completed<R>>,
    fetch: &impl Fn(T, &mut Provider, &mut Collector) -> Result<R>,
) -> Result<()> {
    let _panic_guard = PanicStopGuard { stop };
    std::iter::from_fn(|| {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        match jobs.lock() {
            Ok(mut jobs) => jobs.next().map(Ok),
            Err(_) => {
                stop.store(true, Ordering::Release);
                Some(Err(Error::Integrity(
                    "source job queue lock poisoned".into(),
                )))
            }
        }
    })
    .try_for_each(|next| {
        let (index, job) = next?;
        let mut evidence = Collector::new(max_attempts, None);
        let result = fetch(job, &mut provider, &mut evidence);
        send.send((index, evidence, result))
            .map_err(|_| Error::Integrity("source evidence receiver closed".into()))
    })
}

pub(super) fn join<T>(handle: std::io::Result<thread::ScopedJoinHandle<'_, T>>) -> Result<T> {
    handle?
        .join()
        .map_err(|_| Error::Integrity("source worker panicked".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Dataset, Gap};
    use crate::policy::Policy;

    #[test]
    fn collect_rejects_zero_workers_and_merges_contiguously_with_failure_evidence() -> Result<()> {
        let policy: Policy = toml::from_str(include_str!("../../policy.toml"))?;
        let mut provider = Provider::live_free(&policy);
        let mut collector = Collector::new(1, None);
        assert!(matches!(
            collect(
                &mut provider,
                &mut collector,
                0,
                1,
                [1_usize].into_iter(),
                |j, _, _| Ok(j)
            ),
            Err(Error::Invalid(_))
        ));

        // Deterministic job-order merge even when job 0 sleeps longer than job 2.
        let out = collect(
            &mut provider,
            &mut collector,
            2,
            1,
            0_usize..3,
            |job, _, evidence| {
                if job == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                evidence.gaps.push(Gap {
                    subject: None,
                    dataset: Dataset::Prices,
                    code: "job".into(),
                    detail: format!("job-{job}"),
                });
                Ok(job)
            },
        )?;
        assert_eq!(out, vec![0, 1, 2]);
        let details: Vec<_> = collector.gaps.iter().map(|g| g.detail.as_str()).collect();
        assert_eq!(details, vec!["job-0", "job-1", "job-2"]);

        // Failing worker retains completed contiguous + failing-job forensic evidence.
        let mut partial = Collector::new(1, None);
        let failed = collect(
            &mut provider,
            &mut partial,
            2,
            1,
            0_usize..3,
            |job, _, evidence| {
                evidence.gaps.push(Gap {
                    subject: None,
                    dataset: Dataset::Prices,
                    code: "job".into(),
                    detail: format!("job-{job}"),
                });
                if job == 2 {
                    return Err(Error::Source("boom".into()));
                }
                Ok(job)
            },
        );
        assert!(failed.is_err());
        assert!(partial.gaps.iter().any(|g| g.detail == "job-2"));
        Ok(())
    }

    #[test]
    fn failure_keeps_evidence_from_successful_jobs_behind_a_slow_job() -> Result<()> {
        let policy: Policy = toml::from_str(include_str!("../../policy.toml"))?;
        let mut provider = Provider::live_free(&policy);
        let mut collector = Collector::new(1, None);
        let result = collect(
            &mut provider,
            &mut collector,
            2,
            1,
            0_usize..3,
            |job, _, evidence| {
                if job == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                evidence.gaps.push(Gap {
                    subject: None,
                    dataset: Dataset::Prices,
                    code: "job".into(),
                    detail: format!("job-{job}"),
                });
                if job == 2 {
                    return Err(Error::Source("boom".into()));
                }
                Ok(job)
            },
        );
        assert!(result.is_err());
        let details: Vec<_> = collector.gaps.iter().map(|g| g.detail.as_str()).collect();
        assert_eq!(details, vec!["job-0", "job-1", "job-2"]);
        Ok(())
    }
}
