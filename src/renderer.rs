use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportState {
    NoMedia,
    Stopped,
    Playing,
    Paused,
}

impl TransportState {
    pub fn upnp_name(self) -> &'static str {
        match self {
            Self::NoMedia => "NO_MEDIA_PRESENT",
            Self::Stopped => "STOPPED",
            Self::Playing => "PLAYING",
            Self::Paused => "PAUSED_PLAYBACK",
        }
    }
}

#[derive(Debug)]
pub struct TransportSnapshot {
    pub state: TransportState,
    pub uri: String,
    pub metadata: String,
    pub volume: u8,
    pub muted: bool,
    pub position_seconds: u64,
}

pub struct Renderer {
    pub uuid: String,
    transport: Mutex<TransportSnapshot>,
}

impl Renderer {
    pub fn new(uuid: String) -> Self {
        Self {
            uuid,
            transport: Mutex::new(TransportSnapshot {
                state: TransportState::NoMedia,
                uri: String::new(),
                metadata: String::new(),
                volume: 50,
                muted: false,
                position_seconds: 0,
            }),
        }
    }

    pub fn snapshot(&self) -> TransportSnapshot {
        let state = self.transport.lock().expect("renderer state poisoned");
        TransportSnapshot {
            state: state.state,
            uri: state.uri.clone(),
            metadata: state.metadata.clone(),
            volume: state.volume,
            muted: state.muted,
            position_seconds: state.position_seconds,
        }
    }

    pub fn set_uri(&self, uri: String, metadata: String) {
        let mut state = self.transport.lock().expect("renderer state poisoned");
        state.uri = uri;
        state.metadata = metadata;
        state.position_seconds = 0;
        state.state = if state.uri.is_empty() {
            TransportState::NoMedia
        } else {
            TransportState::Stopped
        };
    }

    pub fn play(&self) -> Result<(), &'static str> {
        let mut state = self.transport.lock().expect("renderer state poisoned");
        if state.uri.is_empty() {
            return Err("NO_MEDIA_PRESENT");
        }
        state.state = TransportState::Playing;
        Ok(())
    }

    pub fn pause(&self) -> Result<(), &'static str> {
        let mut state = self.transport.lock().expect("renderer state poisoned");
        if state.state != TransportState::Playing {
            return Err("TRANSITION_NOT_AVAILABLE");
        }
        state.state = TransportState::Paused;
        Ok(())
    }

    pub fn stop(&self) {
        let mut state = self.transport.lock().expect("renderer state poisoned");
        if !state.uri.is_empty() {
            state.state = TransportState::Stopped;
        }
    }

    pub fn seek(&self, seconds: u64) -> Result<(), &'static str> {
        let mut state = self.transport.lock().expect("renderer state poisoned");
        if state.uri.is_empty() {
            return Err("NO_MEDIA_PRESENT");
        }
        state.position_seconds = seconds;
        Ok(())
    }

    pub fn set_volume(&self, volume: u8) {
        self.transport
            .lock()
            .expect("renderer state poisoned")
            .volume = volume.min(100);
    }

    pub fn set_mute(&self, muted: bool) {
        self.transport
            .lock()
            .expect("renderer state poisoned")
            .muted = muted;
    }
}

#[cfg(test)]
mod tests {
    use super::{Renderer, TransportState};

    #[test]
    fn transport_requires_media_before_playback() {
        let renderer = Renderer::new("test".to_owned());
        assert_eq!(renderer.play(), Err("NO_MEDIA_PRESENT"));

        renderer.set_uri("http://media/song.flac".to_owned(), String::new());
        assert_eq!(renderer.snapshot().state, TransportState::Stopped);
        renderer.play().unwrap();
        assert_eq!(renderer.snapshot().state, TransportState::Playing);
        renderer.pause().unwrap();
        assert_eq!(renderer.snapshot().state, TransportState::Paused);
    }
}
