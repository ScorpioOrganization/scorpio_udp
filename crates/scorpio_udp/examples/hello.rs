//! Two sides in one program: one sends a message, the other one answers.
//!
//! `docs/introduction.md` refers to this. Run it with `cargo run -p scorpio_udp --example hello`.

use std::error::Error;

use scorpio_udp::endpoint::{Config, Qos, StreamConfig};
use scorpio_udp::socket::Socket;
use scorpio_udp::udp::{UdpConfig, UdpTransport};

/// Both sides have to know what each stream number is for.
const GREETINGS: u16 = 7;

async fn base(socket: Socket) {
    let connection = socket.accept().await.expect("the socket works");
    let request = connection.accept().await.expect("the rover opens a stream");
    let stream = request.accept(&StreamConfig::default()).expect("it is still wanted");
    while let Some(message) = stream.recv().await {
        println!("base got: {}", String::from_utf8_lossy(&message));
        let _ = stream.send(b"hello rover".to_vec()).await;
    }
    socket.close().await;
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let listen = UdpTransport::bind("127.0.0.1:5000".parse()?, UdpConfig::default())?;
    let base = tokio::spawn(base(Socket::start(listen, &Config::default())?));

    let transport = UdpTransport::bind("127.0.0.1:0".parse()?, UdpConfig::default())?;
    let rover = Socket::start(transport, &Config::default())?;
    let connection = rover.connect("127.0.0.1:5000".parse()?).await?;
    let stream = connection.open(GREETINGS, Qos::ReliableOrdered, &StreamConfig::default()).await?;
    stream.send(b"hello base".to_vec()).await.map_err(|(why, _)| format!("{why:?}"))?;
    println!("rover got: {}", String::from_utf8_lossy(&stream.recv().await.ok_or("the stream ended")?));

    // Everything that was sent arrives before the stream ends.
    stream.close().await;
    rover.close().await;
    base.await?;
    Ok(())
}
