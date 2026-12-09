//! A bounded group of scoped workers. The coordinator stages each completed
//! job as soon as it arrives and drains the group before returning.

use std::{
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
            stop.store(true, Ordering::Relaxed);
        }
        drop(send);
        let (mut completed, failure) = receive.into_iter().fold(
            (Vec::new(), None),
            |(mut completed, failure), (index, evidence, result)| match result {
                Ok(value) => {
                    if failure.is_none() {
                        completed.push((index, evidence, value));
                    }
                    (completed, failure)
                }
                Err(error) => {
                    stop.store(true, Ordering::Relaxed);
                    (completed, failure.or(Some(error)))
                }
            },
        );
        let failure = handles.into_iter().fold(failure, |failure, handle| {
            failure.or(join(handle).and_then(|result| result).err())
        });
        if let Some(error) = failure {
            return Err(error);
        }
        completed.sort_unstable_by_key(|(index, _, _)| *index);
        let mut results = Vec::with_capacity(completed.len());
        for (_, evidence, value) in completed {
            collector.merge(evidence)?;
            results.push(value);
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
    std::iter::from_fn(|| {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match jobs.lock() {
            Ok(mut jobs) => jobs.next().map(Ok),
            Err(_) => Some(Err(Error::Integrity(
                "source job queue lock poisoned".into(),
            ))),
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
    fn collect_rejects_zero_workers_and_merges_only_when_all_succeed() -> Result<()> {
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

        // Failing worker must leave caller collector completely clean.
        let mut clean = Collector::new(1, None);
        let failed = collect(
            &mut provider,
            &mut clean,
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
        assert!(clean.gaps.is_empty());
        assert!(clean.attempts.is_empty());
        Ok(())
    }
}
