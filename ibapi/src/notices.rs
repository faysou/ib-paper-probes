//! Records every notice a client's notice stream delivers, logs it in full, and lets a probe
//! wait for a code.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ibapi::notices::{Notice, NoticeEvent, NoticeStream};
use ibapi::Client;

use crate::link;
use crate::run::Run;

#[derive(Clone, Debug)]
pub struct Record {
    pub at: Instant,
    pub client: String,
    pub code: i32,
    pub request_id: Option<i32>,
    pub message: String,
}

impl Record {
    pub fn describe(&self, run: &Run) -> String {
        format!(
            "{} [{}] code={} req={} \"{}\"",
            run.clock(self.at),
            self.client,
            self.code,
            self.request_id.map_or("-".into(), |id| id.to_string()),
            self.message
        )
    }
}

/// Every notice of every recorded client, in arrival order.
#[derive(Clone, Default)]
pub struct Notices {
    records: Arc<Mutex<Vec<Record>>>,
}

impl Notices {
    pub fn new() -> Notices {
        Notices::default()
    }

    /// Reads `stream` until it ends, logging each notice under `notice/<client>`.
    pub fn record(&self, run: &Run, client: &str, stream: NoticeStream) {
        self.record_inner(run, client, stream, None);
    }

    /// [`Notices::record`], and logs `source`'s link state (`Client::link_state()`) under
    /// `link/<client>` after each notice and whenever it changes (checked once a second).
    pub fn record_with_link(
        &self,
        run: &Run,
        client: &str,
        stream: NoticeStream,
        source: Arc<Client>,
    ) {
        link::watch(run, client, source.clone());
        self.record_inner(run, client, stream, Some(source));
    }

    fn record_inner(
        &self,
        run: &Run,
        client: &str,
        mut stream: NoticeStream,
        source: Option<Arc<Client>>,
    ) {
        let records = self.records.clone();
        let run = run.clone();
        let client = client.to_string();
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let notice = match event {
                    NoticeEvent::Notice(notice) => notice,
                    NoticeEvent::Gap(gap) => {
                        run.line(&format!("notice/{client}"), format!("gap {gap:?}"));
                        continue;
                    }
                    NoticeEvent::DroppedFrame(_) => {
                        run.line(&format!("notice/{client}"), "a frame was dropped");
                        continue;
                    }
                };
                let record = to_record(&client, &notice);
                run.line(&format!("notice/{client}"), describe(&notice));
                lock(&records).push(record);
                if let Some(source) = &source {
                    link::log(&run, &client, source);
                }
            }
            run.line(&format!("notice/{client}"), "notice stream ended");
        });
    }

    pub fn all(&self) -> Vec<Record> {
        lock(&self.records).clone()
    }

    /// Records of `client` (any client when `None`) with one of `codes`, at or after `from`.
    pub fn find(&self, client: Option<&str>, codes: &[i32], from: Instant) -> Vec<Record> {
        lock(&self.records)
            .iter()
            .filter(|r| {
                r.at >= from && codes.contains(&r.code) && client.is_none_or(|c| r.client == c)
            })
            .cloned()
            .collect()
    }

    /// Waits up to `limit` for a notice of `client` with one of `codes` at or after `from`.
    pub async fn wait_for(
        &self,
        client: Option<&str>,
        codes: &[i32],
        from: Instant,
        limit: Duration,
    ) -> Option<Record> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(found) = self.find(client, codes, from).into_iter().next() {
                return Some(found);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn lock(records: &Mutex<Vec<Record>>) -> std::sync::MutexGuard<'_, Vec<Record>> {
    records.lock().unwrap_or_else(|e| e.into_inner())
}

fn to_record(client: &str, notice: &Notice) -> Record {
    Record {
        at: Instant::now(),
        client: client.to_string(),
        code: notice.code,
        request_id: notice.request_id,
        message: notice.message.clone(),
    }
}

/// `code=... req=... "message"` plus the parsed farm and pending order ids where present.
pub fn describe(notice: &Notice) -> String {
    let mut text = format!(
        "code={} req={} \"{}\"",
        notice.code,
        notice.request_id.map_or("-".into(), |id| id.to_string()),
        notice.message
    );
    if let Some(farm) = notice.data_farm() {
        text.push_str(&format!(
            " farm={:?}/{:?}/{}",
            farm.kind,
            farm.status,
            farm.name.as_deref().unwrap_or("?")
        ));
    }
    if let Some(ids) = notice.pending_order_ids() {
        text.push_str(&format!(" pending_ids={ids:?}"));
    }
    text
}
