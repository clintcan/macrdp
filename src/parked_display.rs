//! One private, short-lived menu endpoint per parked desktop. A menu opened
//! before a reconnect cannot address the next desktop, even in the same agent.
use crate::local_socket;
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
};

/// Detach forces gathering on connection only. Neither that implicit
/// gather nor a failed lock authorizes a return to the unlocked console.
pub fn may_return(normal: bool, requested: bool, outcome: crate::privacy::Return) -> bool {
    normal && requested && outcome == crate::privacy::Return::Keep
}

pub struct Offer {
    listener: UnixListener,
    path: PathBuf,
}

impl Offer {
    pub fn publish() -> Option<Self> {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).ok()?;
        let path = local_socket::app_support_path(&format!(
            "park-{}-{:x}.sock",
            std::process::id(),
            u64::from_ne_bytes(nonce)
        ))?;
        Self::bind(path)
            .map_err(|error| {
                tracing::warn!(%error, "cannot offer virtual display removal in the menu");
            })
            .ok()
    }

    fn bind(path: PathBuf) -> std::io::Result<Self> {
        let listener = local_socket::bind_private(&path)?;
        Ok(Self { listener, path })
    }

    pub async fn requested(&self) -> UnixStream {
        loop {
            let Ok((mut stream, _)) = self.listener.accept().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            // A probe or an empty connection is never a release request.
            if local_socket::peer_allowed(&stream, false)
                && matches!(
                    tokio::time::timeout(Duration::from_secs(1), stream.read_u8()).await,
                    Ok(Ok(b'R'))
                )
            {
                return stream;
            }
        }
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn keeping_a_locked_desktop_also_keeps_its_windows() {
        use crate::privacy::Return::{Keep, Locked, Protected, Unconfirmed};
        assert!(Locked.should_release(true));
        assert!(!Locked.should_release(false));
        assert!(!may_return(true, true, Locked));
        for outcome in [Keep, Protected, Unconfirmed] {
            assert!(!outcome.should_release(false));
            assert!(!outcome.should_release(true));
        }
    }

    #[test]
    fn only_an_explicit_opt_in_returns_windows_after_normal_disconnect() {
        use crate::privacy::Return::{Keep, Protected, Unconfirmed};
        assert!(!may_return(true, false, Keep));
        assert!(!may_return(false, true, Keep));
        assert!(!may_return(true, true, Unconfirmed));
        assert!(!may_return(true, true, Protected));
        assert!(may_return(true, true, Keep));
    }

    #[tokio::test]
    async fn only_an_explicit_request_for_this_park_can_release() {
        let path = PathBuf::from(format!("/tmp/macrdp-park-{}.sock", std::process::id()));
        let offer = Offer::bind(path.clone()).unwrap();
        drop(UnixStream::connect(&path).await.unwrap());
        let mut client = UnixStream::connect(&path).await.unwrap();
        client.write_all(b"?").await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), offer.requested())
                .await
                .is_err()
        );
        let mut client = UnixStream::connect(&path).await.unwrap();
        client.write_all(b"R").await.unwrap();
        let mut reply = tokio::time::timeout(Duration::from_secs(2), offer.requested())
            .await
            .unwrap();
        reply.write_all(b"Y").await.unwrap();
        assert_eq!(client.read_u8().await.unwrap(), b'Y');
        drop(offer);
        assert!(!path.exists());
        assert!(UnixStream::connect(&path).await.is_err());
    }
}
