//! `ibprobe`: live probes of TWS behavior on a paper account.

mod checks;
mod instruments;
mod link;
mod mask;
mod net;
mod notices;
mod orders;
mod place;
mod probe;
mod probes;
mod run;
mod tws;
mod updates;
mod verdict;

use std::panic::AssertUnwindSafe;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use futures::FutureExt;

use crate::probe::{Args, NOTHING};
use crate::run::Run;
use crate::verdict::{Finding, Verdict};

#[derive(Parser)]
#[command(
    name = "ibprobe",
    about = "Live probes of TWS behavior on a paper account"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Lists the probes: name, needs, duration, what each places, and its question.
    List,
    /// Runs one probe.
    Run {
        name: String,
        /// The probe's options, as `list` shows them.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Lists the open orders of the probe client ids; exit 4 when there is one.
    Orders,
    /// Cancels the open orders of the probe client ids; exit 4 when one stays open.
    Cancel {
        /// Extra `<client id>:<order id>` pairs, for held orders that no listing shows.
        #[arg(long, value_delimiter = ',')]
        ids: Vec<String>,
    },
    /// Places one EUR.USD or MES order as a probe client ID and leaves it at TWS.
    Place {
        #[arg(long)]
        client: i32,
        /// Sell instead of buy.
        #[arg(long)]
        sell: bool,
        /// Trade this MES month instead of EUR.USD.
        #[arg(long)]
        mes: Option<place::Month>,
        /// 20,000 for EUR.USD and 1 for MES without it.
        #[arg(long)]
        quantity: Option<f64>,
        /// Rest at this price instead of trading at the market.
        #[arg(long)]
        limit: Option<f64>,
        /// The order reference; each order gets its own without it.
        #[arg(long)]
        order_ref: Option<String>,
    },
    /// Checks that TWS answers and reports its link and farms usable; exit 3 when not.
    Tws {
        /// Seconds to wait for a usable link; 0 checks once after 4 s.
        #[arg(long, default_value_t = 0)]
        wait_ok: u64,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|info| {
        eprintln!("{}", mask::mask(&info.to_string()))
    }));
    let code = match Cli::parse().command {
        Command::List => {
            probes::all()
                .iter()
                .for_each(|entry| println!("{}", entry.head.summary()));
            0
        }
        Command::Run { name, args } => run_probe(&name, args).await,
        Command::Orders => checks::orders(&Run::start("orders")).await,
        Command::Cancel { ids } => checks::cancel(&Run::start("cancel"), &ids).await,
        Command::Place {
            client,
            sell,
            mes,
            quantity,
            limit,
            order_ref,
        } => {
            place::place(
                &Run::start("place"),
                client,
                sell,
                mes,
                quantity,
                limit,
                order_ref,
            )
            .await
        }
        Command::Tws { wait_ok } => checks::tws(&Run::start("tws"), wait_ok).await,
    };
    ExitCode::from(code)
}

async fn run_probe(name: &str, args: Vec<String>) -> u8 {
    let Some(entry) = probes::all()
        .into_iter()
        .find(|entry| entry.head.name == name)
    else {
        eprintln!("no probe named {name}; `ibprobe list` shows them");
        return 2;
    };
    let head = entry.head;
    let args = match Args::parse(head, args) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let run = Run::start(&args.log_name(head));
    run.raw(&head.header());
    // A rehearsal connects nowhere, so it has no orders to sweep
    let rehearsal = args.has("--rehearse");
    let (mut findings, mut code) = match AssertUnwindSafe((entry.run)(run.clone(), args))
        .catch_unwind()
        .await
    {
        Ok(Ok(findings)) => (findings, 0),
        Ok(Err(e)) => (vec![Finding::stopped(&e.to_string())], 1),
        Err(_) => (vec![Finding::stopped("the probe panicked")], 1),
    };
    if findings.is_empty() {
        findings.push(Finding::new(
            "the probe reports at least one claim",
            Verdict::NotObserved,
            vec![],
        ));
    }
    run.finish(head.name, &findings);
    if head.places != NOTHING && !rehearsal && checks::sweep(&run, head.clients).await != 0 {
        code = 4;
    }
    run.verdict(&findings);
    code
}
