//! Explicit live check. Run only on request: this briefly publishes a test activity.
use hygger_presence_lib::discord_rpc::{ActivityPayload, DefaultRpcConnector, RpcConnector};
use std::{thread, time::Duration};

fn main() -> Result<(), String> {
    let client = std::env::var("HYGGER_TEST_CLIENT_ID").map_err(|_| "Set HYGGER_TEST_CLIENT_ID")?;
    let mut connection = DefaultRpcConnector::default().connect(client.trim())?;
    println!("READY");
    let mut activity = ActivityPayload {
        details: Some("Hygger Presence verification".into()),
        state: Some("Reading".into()),
        ..Default::default()
    };
    let result = (|| {
        connection.update(&activity)?;
        println!("SET_ACTIVITY Reading acknowledged");
        thread::sleep(Duration::from_secs(3));
        activity.state = Some("Paused".into());
        connection.update(&activity)?;
        println!("SET_ACTIVITY Paused acknowledged");
        thread::sleep(Duration::from_secs(3));
        Ok::<(), String>(())
    })();
    connection.clear()?;
    println!("CLEAR acknowledged");
    connection.close();
    result
}
