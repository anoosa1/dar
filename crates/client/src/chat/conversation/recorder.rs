//! Recording a voice note with the browser's own recorder. Dar turns what it makes into the
//! format WhatsApp and Discord play.

use std::time::Duration;

use futures::channel::oneshot;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::ui::window;

const FORMATS: [&str; 3] = [
    "audio/ogg;codecs=opus",
    "audio/webm;codecs=opus",
    "audio/mp4",
];

/// A recording in progress; dropping it turns the microphone off.
struct Take {
    stream: web_sys::MediaStream,
    recorder: web_sys::MediaRecorder,
    parts: js_sys::Array,
    _on_data: Closure<dyn FnMut(web_sys::BlobEvent)>,
}

impl Drop for Take {
    fn drop(&mut self) {
        self.recorder.set_ondataavailable(None);
        self.recorder.set_onstop(None);
        if self.recorder.state() != web_sys::RecordingState::Inactive {
            let _ = self.recorder.stop();
        }
        for track in self.stream.get_tracks().iter() {
            track.unchecked_into::<web_sys::MediaStreamTrack>().stop();
        }
    }
}

impl Take {
    async fn begin() -> Result<Self, JsValue> {
        let sound = js_sys::Object::new();
        for option in ["echoCancellation", "noiseSuppression", "autoGainControl"] {
            js_sys::Reflect::set(&sound, &option.into(), &true.into())?;
        }
        let wanted = web_sys::MediaStreamConstraints::new();
        wanted.set_audio(&sound);
        let stream: web_sys::MediaStream = JsFuture::from(
            window()
                .navigator()
                .media_devices()?
                .get_user_media_with_constraints(&wanted)?,
        )
        .await?
        .unchecked_into();
        let options = web_sys::MediaRecorderOptions::new();
        if let Some(format) = FORMATS
            .into_iter()
            .find(|f| web_sys::MediaRecorder::is_type_supported(f))
        {
            options.set_mime_type(format);
        }
        let recorder = web_sys::MediaRecorder::new_with_media_stream_and_media_recorder_options(
            &stream, &options,
        )?;
        let parts = js_sys::Array::new();
        let on_data = Closure::<dyn FnMut(web_sys::BlobEvent)>::new({
            let parts = parts.clone();
            move |event: web_sys::BlobEvent| {
                if let Some(part) = event.data() {
                    parts.push(&part);
                }
            }
        });
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        recorder.start()?;
        Ok(Self {
            stream,
            recorder,
            parts,
            _on_data: on_data,
        })
    }

    async fn finish(self) -> Option<web_sys::Blob> {
        let (done, wait) = oneshot::channel::<()>();
        let mut done = Some(done);
        let on_stop = Closure::<dyn FnMut()>::new(move || {
            if let Some(done) = done.take() {
                let _ = done.send(());
            }
        });
        self.recorder
            .set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        self.recorder.stop().ok()?;
        wait.await.ok()?;
        let mime = self.recorder.mime_type();
        let options = web_sys::BlobPropertyBag::new();
        options.set_type(mime.split(';').next().unwrap_or("audio/webm"));
        web_sys::Blob::new_with_blob_sequence_and_options(&self.parts, &options)
            .ok()
            .filter(|b| b.size() > 0.0)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Recording {
    Off,
    /// The browser is asking for the microphone.
    Asking,
    On,
}

#[derive(Clone, Copy)]
pub(super) struct Recorder {
    pub state: RwSignal<Recording>,
    pub seconds: RwSignal<u32>,
    take: StoredValue<Option<Take>, LocalStorage>,
    timer: StoredValue<Option<IntervalHandle>>,
}

impl Recorder {
    pub fn new() -> Self {
        let this = Self {
            state: RwSignal::new(Recording::Off),
            seconds: RwSignal::new(0),
            take: StoredValue::new_local(None),
            timer: StoredValue::new(None),
        };
        on_cleanup(move || {
            this.clear();
        });
        this
    }

    fn clear(self) -> Option<Take> {
        if let Some(Some(timer)) = self.timer.try_update_value(Option::take) {
            timer.clear();
        }
        self.state.try_set(Recording::Off);
        self.take.try_update_value(Option::take).flatten()
    }

    pub fn start(self, on_blocked: Callback<()>) {
        if self.state.get_untracked() != Recording::Off {
            return;
        }
        self.state.set(Recording::Asking);
        self.seconds.set(0);
        spawn_local(async move {
            let take = Take::begin().await;
            // The person may have cancelled or left the chat meanwhile.
            if self.state.try_get_untracked() != Some(Recording::Asking) {
                return;
            }
            let Ok(take) = take else {
                self.state.set(Recording::Off);
                on_blocked.try_run(());
                return;
            };
            self.take.set_value(Some(take));
            self.state.set(Recording::On);
            let timer = set_interval_with_handle(
                move || {
                    self.seconds.try_update(|s| *s += 1);
                },
                Duration::from_secs(1),
            );
            self.timer.set_value(timer.ok());
        });
    }

    pub fn cancel(self) {
        self.clear();
    }

    /// Ends the recording and gives what was said.
    pub async fn stop(self) -> Option<web_sys::Blob> {
        self.clear()?.finish().await
    }
}
