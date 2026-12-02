//! Deterministic ATP listen/connect/send/recv loopback via C-ABI.

#![cfg(not(target_arch = "wasm32"))]

use adesh_runtime::aot_store_string;
use adesh_runtime::net::c_abi::{
    adesh_atp_accept, adesh_atp_close, adesh_atp_connect, adesh_atp_listen, adesh_atp_local_port,
    adesh_atp_recv, adesh_atp_send,
};
use std::thread;
use std::time::Duration;

#[test]
fn atp_cabi_listen_connect_send_recv_loopback() {
    let listen_h = adesh_atp_listen(aot_store_string("127.0.0.1:0".into()));
    assert!(listen_h > 0, "listen handle");
    let port = adesh_atp_local_port(listen_h);
    assert!(port > 0, "ephemeral port assigned");

    let conn_h = adesh_atp_connect(aot_store_string(format!("127.0.0.1:{port}")));
    assert!(conn_h > 0, "client connect handle");

    let mut server_conn = 0i64;
    let mut client_connected = false;
    for _ in 0..100 {
        if server_conn <= 0 {
            server_conn = adesh_atp_accept(listen_h);
        }
        let msg =
            adesh_runtime::aot_value_as_string(adesh_atp_recv(conn_h) as u64).unwrap_or_default();
        if msg.contains("\"connected\"") {
            client_connected = true;
        }
        if server_conn > 0 && client_connected {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(server_conn > 0, "server accepted connection");
    assert!(client_connected, "client observed connected delivery");

    let send_rc = adesh_atp_send(conn_h, aot_store_string("hello-atp-cabi".into()), -1);
    assert_eq!(send_rc, 0);

    let mut got = String::new();
    for _ in 0..100 {
        let msg = adesh_runtime::aot_value_as_string(adesh_atp_recv(server_conn) as u64)
            .unwrap_or_default();
        if msg.contains("hello-atp-cabi") {
            got = msg;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        got.contains("hello-atp-cabi"),
        "server should receive client payload, got: {got}"
    );

    assert_eq!(adesh_atp_close(conn_h), 0);
    assert_eq!(adesh_atp_close(server_conn), 0);
    assert_eq!(adesh_atp_close(listen_h), 0);
}
