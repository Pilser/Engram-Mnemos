use mnemos_cli::Cli;

pub(crate) async fn dispatch_document_create(
    cli: &Cli,
    title: &str,
    description: &str,
    domain: &str,
    source_artifact: Option<u64>,
) -> i32 {
    match cli
        .document_create(title, description, domain, source_artifact)
        .await
    {
        Ok(id) => {
            println!("{id}");
            0
        }
        Err(error) => {
            eprintln!("engram: error: document create failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_document_info(cli: &Cli, id: u64) -> i32 {
    match cli.document_info(id).await {
        Ok(info) => match serde_json::to_string(&info) {
            Ok(json) => {
                println!("{json}");
                0
            }
            Err(error) => {
                eprintln!("engram: error: failed to encode document info: {error}");
                1
            }
        },
        Err(error) => {
            eprintln!("engram: error: document info failed: {error}");
            1
        }
    }
}

pub(crate) async fn dispatch_document_forget(cli: &Cli, id: u64, hard: bool) -> i32 {
    match cli.document_forget(id, hard).await {
        Ok(outcome) => match serde_json::to_string(&outcome) {
            Ok(json) => {
                println!("{json}");
                0
            }
            Err(error) => {
                eprintln!("engram: error: failed to encode outcome: {error}");
                1
            }
        },
        Err(error) => {
            eprintln!("engram: error: document forget failed: {error}");
            1
        }
    }
}
