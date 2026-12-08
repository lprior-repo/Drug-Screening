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
    if provider.synthetic() {
        return jobs.map(|job| fetch(job, provider, collector)).collect();
    }

    let jobs = Mutex::new(jobs.enumerate());
    let stop = AtomicBool::new(false);
    let (send, receive) = mpsc::sync_channel(workers);
    thread::scope(|scope| {
        let handles = (0..workers)
            .filter_map(|_| provider.worker())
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
        let (mut results, failure) = receive.into_iter().fold(
            (Vec::new(), None),
            |(mut results, failure), (index, evidence, result)| {
                let error = match collector.merge(evidence).and(result) {
                    Ok(value) => {
                        results.push((index, value));
                        None
                    }
                    Err(error) => {
                        stop.store(true, Ordering::Relaxed);
                        Some(error)
                    }
                };
                (results, failure.or(error))
            },
        );
        let failure = handles.into_iter().fold(failure, |failure, handle| {
            failure.or(join(handle).and_then(|result| result).err())
        });
        if let Some(error) = failure {
            return Err(error);
        }
        results.sort_unstable_by_key(|(index, _)| *index);
        Ok(results.into_iter().map(|(_, value)| value).collect())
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
