//! Adapt a private Windows byte pipe to the same packet interface as the Unix pair.
use std::{
    io,
    sync::Mutex,
    task::{ready, Context, Poll},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, ReadBuf},
    net::windows::named_pipe::NamedPipeClient,
    sync::mpsc::{self, error::TrySendError},
    task::JoinHandle,
};

#[derive(Debug)]
pub struct Pipe {
    outgoing: mpsc::Sender<Vec<u8>>,
    incoming: Mutex<mpsc::Receiver<Vec<u8>>>,
    bridge: JoinHandle<io::Result<()>>,
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "Tailscale plugin disconnected")
}

impl Pipe {
    pub fn new(pipe: NamedPipeClient) -> Self {
        let (outgoing, mut send) = mpsc::channel::<Vec<u8>>(128);
        let (recv, incoming) = mpsc::channel(128);
        let (mut reader, mut writer) = tokio::io::split(pipe);
        // Each direction owns its entire frame until completion. Never cancel
        // a partially completed read when a write becomes ready, or vice versa.
        let bridge = tokio::spawn(async move {
            let read = async {
                loop {
                    let size = reader.read_u16().await? as usize;
                    if !(7..=1206).contains(&size) {
                        return Err(io::Error::other("invalid Tailscale packet size"));
                    }
                    let mut buffer = vec![0; size];
                    reader.read_exact(&mut buffer).await?;
                    recv.send(buffer).await.map_err(|_| closed())?;
                }
            };
            let write = async {
                while let Some(frame) = send.recv().await {
                    writer.write_all(&frame).await?;
                }
                Ok(())
            };
            tokio::select! { r = read => r, r = write => r }
        });
        Self {
            outgoing,
            incoming: Mutex::new(incoming),
            bridge,
        }
    }

    pub async fn writable(&self) -> io::Result<()> {
        self.outgoing
            .reserve()
            .await
            .map(|_| ())
            .map_err(|_| closed())
    }

    pub fn try_send(&self, data: &[u8]) -> io::Result<usize> {
        let mut frame = Vec::with_capacity(2 + data.len());
        frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
        frame.extend_from_slice(data);
        self.outgoing.try_send(frame).map_err(|err| match err {
            TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
            TrySendError::Closed(_) => closed(),
        })?;
        Ok(data.len())
    }

    pub fn poll_recv(&self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut incoming = self.incoming.lock().expect("Tailscale packet queue");
        let frame = ready!(incoming.poll_recv(cx)).ok_or_else(closed)?;
        buf.put_slice(&frame);
        Poll::Ready(Ok(()))
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.bridge.abort();
    }
}
