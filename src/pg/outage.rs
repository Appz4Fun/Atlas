//! Native attempts may replace a lost session, but never replay an old session's work.
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Unavailable,
    Fatal,
}

pub(crate) enum AttemptOutcome {
    Stopped,
    Unavailable,
    Fatal,
}
impl AttemptOutcome {
    pub(crate) fn from_exit(code: i32, failure: Option<Failure>) -> Self {
        match (code, failure) {
            (_, Some(Failure::Fatal)) => Self::Fatal,
            (_, Some(Failure::Unavailable)) => Self::Unavailable,
            (0, None) => Self::Stopped,
            _ => Self::Fatal,
        }
    }
}

#[derive(Debug)]
pub(crate) struct SessionUnavailable;
impl std::fmt::Display for SessionUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native PostgreSQL session unavailable")
    }
}
impl std::error::Error for SessionUnavailable {}

/// A queued callback rejected by an already-canceled/closed owner did no work.
/// It must not hide a separate storage/invariant failure produced while draining.
#[derive(Debug)]
pub(crate) struct AttemptEnded;
impl std::fmt::Display for AttemptEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native attempt has ended")
    }
}
impl std::error::Error for AttemptEnded {}

/// A bounded read (`fresh_reader::ReadView`) ran out of time before its next statement: the server was slow or silent,
/// as with a statement timeout. A PostgreSQL that stalls during a read answers after the read's own limit, and this
/// must not turn that pause into a fatal exit.
#[derive(Debug)]
pub(crate) struct ReadExpired;
impl std::fmt::Display for ReadExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native reader deadline expired")
    }
}
impl std::error::Error for ReadExpired {}

/// One release's input is past an admission limit (e.g. linked participants): the release's step fails, the owner
/// session does not. On prod one release with too many linked participants ended the session on every start.
#[derive(Debug)]
pub(crate) struct OverAdmission(pub(crate) &'static str);
impl std::fmt::Display for OverAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for OverAdmission {}

/// A post-processing step's read ran past its statement timeout on a busy server: that step is tried again later, the
/// owner session goes on. Ending the attempt for it, as before, dropped every backfill chunk under way, read again from
/// its start: on prod ~87% of the articles saves looked up were ones saved already.
#[derive(Debug)]
/// A context on the PostgreSQL error, which stays in the chain: outside a step's run (a visit's snapshot) the error
/// still ends the attempt as `Unavailable`, as any statement timeout did before.
pub(crate) struct StepTimedOut;
impl std::fmt::Display for StepTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a step's read ran past its statement timeout")
    }
}

pub(crate) fn is_step_timed_out(error: &anyhow::Error) -> bool {
    error.downcast_ref::<StepTimedOut>().is_some()
}

/// Whether `error` is PostgreSQL canceling a statement for its statement timeout.
pub(crate) fn is_statement_timeout(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source.downcast_ref::<postgres::Error>().is_some_and(|pg| {
            pg.code() == Some(&postgres::error::SqlState::QUERY_CANCELED)
                && pg.as_db_error().is_some_and(|db| db.message() == "canceling statement due to statement timeout")
        })
    })
}

pub(crate) fn is_over_admission(error: &anyhow::Error) -> bool {
    error.chain().any(|source| source.is::<OverAdmission>())
}

pub(crate) fn is_attempt_ended(error: &anyhow::Error) -> bool {
    error.chain().any(|source| source.is::<AttemptEnded>())
}

/// Only a PostgreSQL driver's I/O provenance permits a transport retry. An NXV
/// file error with the same OS kind must remain fatal.
pub(crate) fn classify(error: &anyhow::Error) -> Failure {
    for source in error.chain() {
        if source.is::<SessionUnavailable>() || source.is::<AttemptEnded>() || source.is::<ReadExpired>() {
            return Failure::Unavailable;
        }
        if let Some(pg) = source.downcast_ref::<postgres::Error>() {
            // A statement past its own statement_timeout (the stage's reads set 5-10 s) on a busy server: the attempt
            // pauses and reopens; on prod one ended the whole indexer at ~300k articles/s. An administrative cancel
            // ("due to user request") and every other 57014 stay fatal.
            if pg.code() == Some(&postgres::error::SqlState::QUERY_CANCELED)
                && pg.as_db_error().is_some_and(|db| db.message() == "canceling statement due to statement timeout")
            {
                return Failure::Unavailable;
            }
            if let Some(code) = pg.code() {
                // 40P01/40001: PostgreSQL rolled this transaction back to break a deadlock or a serialization
                // conflict (helper writers save beside the owner): the attempt pauses and reopens, the session is fine
                return if (code.code().starts_with("08") && *code != postgres::error::SqlState::PROTOCOL_VIOLATION)
                    || matches!(code.code(), "57P01" | "57P02" | "57P03" | "57P05" | "53300" | "40P01" | "40001")
                {
                    Failure::Unavailable
                } else {
                    Failure::Fatal
                };
            }
            if pg.is_closed() {
                return Failure::Unavailable;
            }
            let mut nested = std::error::Error::source(pg);
            while let Some(source) = nested {
                if let Some(io) = source.downcast_ref::<std::io::Error>() {
                    use std::io::ErrorKind::*;
                    return if matches!(
                        io.kind(),
                        ConnectionRefused
                            | ConnectionReset
                            | ConnectionAborted
                            | BrokenPipe
                            | TimedOut
                            | NotConnected
                            | UnexpectedEof
                            | NotFound
                    ) {
                        Failure::Unavailable
                    } else {
                        Failure::Fatal
                    };
                }
                nested = source.source();
            }
            return Failure::Fatal;
        }
    }
    Failure::Fatal
}

pub(crate) struct Backoff(Duration);
impl Default for Backoff {
    fn default() -> Self {
        Self(Duration::from_secs(1))
    }
}
impl Backoff {
    pub(crate) fn next(&mut self) -> Duration {
        let value = self.0;
        self.0 = (value * 2).min(Duration::from_secs(30));
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "needs ATLAS_PG_TEST_URL"]
    fn a_statement_past_its_timeout_is_told_apart_from_a_cancel() {
        let url = std::env::var("ATLAS_PG_TEST_URL").expect("ATLAS_PG_TEST_URL");
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        client.batch_execute("set statement_timeout = '20ms'").unwrap();
        let timed_out = anyhow::Error::from(client.query("select pg_sleep(1)", &[]).unwrap_err());
        assert!(is_statement_timeout(&timed_out));
        let step = anyhow::Error::from(client.query("select pg_sleep(1)", &[]).unwrap_err()).context(StepTimedOut);
        assert!(is_step_timed_out(&step));
        assert!(!is_step_timed_out(&timed_out));
        // outside a step's run it still pauses indexing, never ends it as fatal
        assert_eq!(classify(&step), Failure::Unavailable);
        let wrapped = step.context("reading a visit's snapshot");
        assert!(is_step_timed_out(&wrapped));
        assert_eq!(classify(&wrapped), Failure::Unavailable);
        // the session is fine after it
        assert_eq!(client.query_one("select 1", &[]).unwrap().get::<_, i32>(0), 1);
    }
    #[test]
    fn a_read_out_of_time_pauses_indexing_rather_than_ending_it() {
        let expired = anyhow::Error::new(ReadExpired).context("reading the word queue");
        assert_eq!(classify(&expired), Failure::Unavailable);
        assert!(!is_attempt_ended(&expired), "the read itself failed, so it must be recorded");
        // by type, not by message
        assert_eq!(classify(&anyhow::anyhow!("native reader deadline expired")), Failure::Fatal);
    }
    #[test]
    fn attempt_end_provenance_is_typed_not_a_matching_message() {
        let canceled = anyhow::Error::new(AttemptEnded).context("queued owner callback");
        assert!(is_attempt_ended(&canceled));
        assert_eq!(classify(&canceled), Failure::Unavailable);
        let independent = anyhow::anyhow!("native attempt has ended");
        assert!(!is_attempt_ended(&independent));
        assert_eq!(classify(&independent), Failure::Fatal);
    }
    #[test]
    fn filesystem_errors_are_fatal_even_with_nested_context() {
        for kind in [std::io::ErrorKind::NotFound, std::io::ErrorKind::TimedOut, std::io::ErrorKind::ConnectionReset] {
            let error = anyhow::Error::new(std::io::Error::from(kind)).context("NXV storage operation");
            assert_eq!(classify(&error), Failure::Fatal);
        }
        assert_eq!(classify(&anyhow::Error::new(SessionUnavailable).context("owner operation")), Failure::Unavailable);
    }
    #[test]
    fn retry_schedule_is_bounded() {
        let mut backoff = Backoff::default();
        assert_eq!((0..9).map(|_| backoff.next().as_secs()).collect::<Vec<_>>(), [1, 2, 4, 8, 16, 30, 30, 30, 30]);
    }

    #[test]
    fn nested_driver_io_is_transient_but_storage_io_is_not() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        // Exercise driver transport provenance inside the same loopback-only
        // sandbox as the LIB suite, without requiring a host Unix socket.
        let peer = std::thread::spawn(move || {
            let until = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // on macOS it is non-blocking too, as the listener is
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                        // Leave the rest of the startup packet unread so closing
                        // the owned peer produces a transport reset, not SQL.
                        stream.read_exact(&mut [0]).unwrap();
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < until, "owned driver peer was not connected");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("owned driver peer failed: {error}"),
                }
            }
        });
        let mut config = postgres::Config::new();
        config
            .host("127.0.0.1")
            .port(address.port())
            .ssl_mode(postgres::config::SslMode::Disable)
            .dbname("example")
            .user("example")
            .connect_timeout(Duration::from_secs(1));
        let error = config.connect(postgres::NoTls).err();
        peer.join().unwrap();
        let error = error.expect("owned peer closes before PostgreSQL startup");
        assert!(std::error::Error::source(&error).is_some_and(|source| source.is::<std::io::Error>()));
        let wrapped = crate::pg::sql::Error::Postgres(error);
        assert_eq!(classify(&anyhow::Error::new(wrapped).context("native SQL callback")), Failure::Unavailable);
        let file = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(classify(&anyhow::Error::new(file).context("NXV callback")), Failure::Fatal);
    }

    #[test]
    fn sql_data_and_authentication_classes_are_fatal() {
        let Some(schema) = super::super::testing::Schema::new() else { return };
        let mut client = schema.pool.get().unwrap();
        let error = client.simple_query("select cast('invalid' as bigint)").unwrap_err();
        assert_eq!(classify(&anyhow::Error::new(error).context("native query")), Failure::Fatal);
        for code in ["08P01", "28P01", "XX001"] {
            let query = format!("do $$ begin raise sqlstate '{code}'; end $$");
            let error = client.simple_query(&query).unwrap_err();
            assert_eq!(classify(&anyhow::Error::new(error).context("native query")), Failure::Fatal, "{code}");
        }
    }
}
