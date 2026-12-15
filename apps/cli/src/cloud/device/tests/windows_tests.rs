use super::*;
use tokio::{io::AsyncReadExt, net::windows::named_pipe::ServerOptions, time::timeout};

// S-1-0-0 is the null SID. It never identifies a signed-in user.
const OTHER: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

#[tokio::test]
async fn rejects_another_pipe_owner_before_sending_a_request() {
    assert_peer_rejected("owner", true).await;
}

#[tokio::test]
async fn rejects_another_server_user_before_sending_a_request() {
    assert_peer_rejected("server", false).await;
}

async fn assert_peer_rejected(label: &str, wrong_owner: bool) {
    let name = format!(r"\\.\pipe\antiburn-test-{}-{label}", std::process::id());
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&name)
        .unwrap();
    let client = ClientOptions::new().open(&name).unwrap();
    server.connect().await.unwrap();
    let user = server_user(&client).unwrap();
    assert_ne!(user, OTHER);
    let result = if wrong_owner {
        verify_peer(client, OTHER, &user)
    } else {
        verify_peer(client, &user, OTHER)
    };
    assert_eq!(result.unwrap_err(), UNAVAILABLE);
    let mut request = Vec::new();
    timeout(Duration::from_secs(2), server.read_to_end(&mut request))
        .await
        .unwrap()
        .unwrap();
    assert!(request.is_empty());
}
