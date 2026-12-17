use hbb_common::ResultType;

fn main() -> ResultType<()> {
    let path = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("STARRY_CONTROL_AGENT_CONFIG").ok())
        .unwrap_or_else(|| "starry-control-agent.yaml".to_owned());
    if path == "--version" || path == "--version-json" {
        let version = format!(
            "{}-patch-v{}",
            env!("CARGO_PKG_VERSION"),
            include_str!("../../PATCH_VERSION").trim()
        );
        if path == "--version-json" {
            println!(
                "{}",
                serde_json::json!({"version":version,"control_major":1,"config_schema":4})
            );
        } else {
            println!("starry-control-agent {version}");
        }
        return Ok(());
    }
    if path == "--check-config" {
        let result = std::env::args()
            .nth(2)
            .ok_or("CONFIG_PATH_REQUIRED")
            .and_then(hbbs::control_agent::check_config);
        match result {
            Ok(()) => println!("{}", serde_json::json!({"valid":true})),
            Err(code) => {
                println!("{}", serde_json::json!({"valid":false,"code":code}));
                std::process::exit(2);
            }
        }
        return Ok(());
    }
    let runtime = hbb_common::tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(hbbs::control_agent::run(path))
        .map_err(hbb_common::anyhow::Error::msg)
}
