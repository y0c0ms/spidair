//! Randomised schedules of a server's connection, with `shuttle` (see `spidair_testkit::race`): the calls run the
//! [`Connection`] the client runs, over a connection that is only a pair of flags. Its lock is tokio's, which runs on
//! shuttle's executor as it is: each wait for it is a point where the other calls go on.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};

use spidair_testkit::race;
use tokio::sync::watch;

use super::*;

/// The process or the socket behind a connection: open until its server dies, or the client drops it.
struct Line {
    open: watch::Sender<bool>,
    /// Whether the server behind it answers.
    healthy: bool,
}

/// A server that dies once: the first connection never answers and ends, every later one works.
struct Server {
    connection: Connection<Line>,
    started: AtomicU32,
    on: AtomicBool,
}

/// How a call ended.
#[derive(Debug, PartialEq)]
enum End {
    Answered,
    /// The connection went away under the call.
    Closed {
        healthy: bool,
    },
    Off,
}

type EndBroken = for<'a> fn(&'a Server, u64) -> spidair_types::BoxFuture<'a, ()>;

impl Server {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            connection: Connection::none(),
            started: AtomicU32::new(0),
            on: AtomicBool::new(true),
        })
    }

    async fn connect(&self) -> Result<Line, End> {
        race::pause().await;
        let healthy = self.started.fetch_add(1, Ordering::SeqCst) > 0;
        Ok(Line {
            open: watch::Sender::new(healthy),
            healthy,
        })
    }

    /// A call as `McpServer::call_tool` makes it: the connection, the answer, and the end of a connection that broke.
    async fn call(&self, end_broken: EndBroken) -> End {
        let allowed = || {
            if self.on.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(End::Off)
            }
        };
        let reached = self
            .connection
            .reach(allowed, self.connect(), |line| (line.healthy, line.open.subscribe()));
        let (number, (healthy, open)) = match reached.await {
            Ok(reached) => reached,
            Err(end) => return end,
        };
        race::pause().await;
        // Dropped by the client, or dead: the transport reads the same.
        if open.has_changed().is_ok() && *open.borrow() {
            return End::Answered;
        }
        end_broken(self, number).await;
        End::Closed { healthy }
    }
}

/// Three calls on a server that dies under the first of them. The calls on the dead connection fail, and the ones that got
/// the next connection are answered: no late clean-up ends a connection that works.
async fn calls_on_a_dying_server(end_broken: EndBroken) {
    let server = Server::new();
    let calls = [(); 3].map(|()| {
        let server = Arc::clone(&server);
        race::spawn(async move { server.call(end_broken).await })
    });
    for call in calls {
        let end = call.await.expect("a call");
        assert_ne!(end, End::Closed { healthy: true }, "a working connection was closed");
    }
    // The dead connection is gone, so the next call gets a new one.
    assert_eq!(server.call(end_broken).await, End::Answered, "the server is back");
}

#[test]
fn a_failing_call_ends_only_its_own_connection() {
    race::explore(|| calls_on_a_dying_server(|server, number| Box::pin(server.connection.end(number))));
}

/// The clean-up as it was: whatever connection is there is taken for the broken one.
fn end_whatever_is_there(server: &Server, _number: u64) -> spidair_types::BoxFuture<'_, ()> {
    Box::pin(server.connection.end_if(|| true))
}

#[test]
#[should_panic(expected = "a working connection was closed")]
fn ending_whatever_connection_is_there_is_found_by_exploration() {
    race::find(|| calls_on_a_dying_server(end_whatever_is_there));
}

/// One schedule that closed a working connection, as the exploration of [`end_whatever_is_there`] printed it. Record it again
/// when the scenario changes.
const FOUND: &str = "91020ed597c3aba7fe99f0df018004d8a44000";

#[test]
#[should_panic(expected = "a working connection was closed")]
fn the_stored_schedule_closes_a_working_connection() {
    race::replay(FOUND, || calls_on_a_dying_server(end_whatever_is_there));
}

/// A server that is turned off while calls connect to it has no connection afterwards, whoever comes first.
#[test]
fn a_server_turned_off_stays_without_a_connection() {
    race::find(|| async {
        let server = Server::new();
        let calls = [(); 2].map(|()| {
            let server = Arc::clone(&server);
            race::spawn(async move {
                server
                    .call(|server, number| Box::pin(server.connection.end(number)))
                    .await
            })
        });
        race::pause().await;
        server
            .connection
            .end_if(|| {
                server.on.store(false, Ordering::SeqCst);
                true
            })
            .await;
        for call in calls {
            call.await.expect("a call");
        }
        assert!(!server.connection.is_up(), "a server that is off is connected");
    });
}
