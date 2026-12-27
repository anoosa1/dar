package main

import (
	"context"
	"io"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"google.golang.org/protobuf/proto"
)

// outFile is a file the runtime prepared for a message, in that message's own folder.
type outFile struct {
	Path     string `json:"path"`
	Kind     string `json:"kind"` // image, video, audio, voice, document, sticker
	Mime     string `json:"mime"`
	FileName string `json:"fileName"`
	Size     int64  `json:"size"`
	Seconds  uint32 `json:"seconds"`
	Width    uint32 `json:"width"`
	Height   uint32 `json:"height"`
	Thumb    []byte `json:"thumb"`
	Waveform []byte `json:"waveform"` // 0 to 100
	Gif      bool   `json:"gif"`
}

const filesPerMessage = 10

var (
	outFolder = regexp.MustCompile(`^[0-9a-f-]{36}\.out$`)
	outName   = regexp.MustCompile(`^[0-9]{1,2}\.part$`)
)

// open reads a prepared file; paths anywhere else are refused.
func (f outFile) open() (*os.File, error) {
	folder, root := filepath.Dir(f.Path), os.Getenv("DAR_CHAT_DOWNLOADS")
	if root == "" || filepath.Dir(folder) != filepath.Clean(root) || !outFolder.MatchString(filepath.Base(folder)) || !outName.MatchString(filepath.Base(f.Path)) {
		return nil, fail("invalidInput", "Files to send come from the runtime's folder.")
	}
	return os.Open(f.Path)
}

func (f outFile) name() string {
	if f.FileName != "" {
		return f.FileName
	}
	return "file"
}

// waMessage uploads a file to WhatsApp and builds the message that shows it.
func (a *account) waMessage(ctx context.Context, f outFile, caption string, quote *waE2E.ContextInfo) (*waE2E.Message, error) {
	media, ok := map[string]whatsmeow.MediaType{
		"image": whatsmeow.MediaImage, "sticker": whatsmeow.MediaImage, "video": whatsmeow.MediaVideo,
		"audio": whatsmeow.MediaAudio, "voice": whatsmeow.MediaAudio, "document": whatsmeow.MediaDocument,
	}[f.Kind]
	if !ok {
		return nil, fail("invalidInput", "This kind of file cannot be sent.")
	}
	file, err := f.open()
	if err != nil {
		return nil, err
	}
	defer file.Close()
	// The encrypted copy lies next to the file, in the folder that is removed afterwards.
	sealed, err := os.OpenFile(f.Path+".enc", os.O_RDWR|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return nil, err
	}
	defer func() {
		_ = sealed.Close()
		_ = os.Remove(sealed.Name())
	}()
	up, err := a.client.UploadReader(ctx, file, sealed, media)
	if err != nil {
		return nil, fail("uploadFailed", "WhatsApp did not take the file.")
	}
	return waFile(f, up, caption, quote), nil
}

func waFile(f outFile, up whatsmeow.UploadResponse, caption string, quote *waE2E.ContextInfo) *waE2E.Message {
	link, path, size, mime := proto.String(up.URL), proto.String(up.DirectPath), proto.Uint64(up.FileLength), proto.String(f.Mime)
	text := func(value string) *string {
		if value == "" {
			return nil
		}
		return proto.String(value)
	}
	switch f.Kind {
	case "image":
		return &waE2E.Message{ImageMessage: &waE2E.ImageMessage{
			URL: link, DirectPath: path, MediaKey: up.MediaKey, FileEncSHA256: up.FileEncSHA256, FileSHA256: up.FileSHA256, FileLength: size,
			Mimetype: mime, Width: proto.Uint32(f.Width), Height: proto.Uint32(f.Height), JPEGThumbnail: f.Thumb, Caption: text(caption), ContextInfo: quote,
		}}
	case "sticker":
		return &waE2E.Message{StickerMessage: &waE2E.StickerMessage{
			URL: link, DirectPath: path, MediaKey: up.MediaKey, FileEncSHA256: up.FileEncSHA256, FileSHA256: up.FileSHA256, FileLength: size,
			Mimetype: mime, Width: proto.Uint32(f.Width), Height: proto.Uint32(f.Height), ContextInfo: quote,
		}}
	case "video":
		return &waE2E.Message{VideoMessage: &waE2E.VideoMessage{
			URL: link, DirectPath: path, MediaKey: up.MediaKey, FileEncSHA256: up.FileEncSHA256, FileSHA256: up.FileSHA256, FileLength: size,
			Mimetype: mime, Width: proto.Uint32(f.Width), Height: proto.Uint32(f.Height), Seconds: proto.Uint32(f.Seconds), JPEGThumbnail: f.Thumb,
			GifPlayback: proto.Bool(f.Gif), StreamingSidecar: up.StreamingSidecar, Caption: text(caption), ContextInfo: quote,
		}}
	case "audio", "voice":
		m := &waE2E.AudioMessage{
			URL: link, DirectPath: path, MediaKey: up.MediaKey, FileEncSHA256: up.FileEncSHA256, FileSHA256: up.FileSHA256, FileLength: size,
			Mimetype: mime, Seconds: proto.Uint32(f.Seconds), StreamingSidecar: up.StreamingSidecar, ContextInfo: quote,
		}
		if f.Kind == "voice" {
			m.PTT, m.Waveform, m.Mimetype = proto.Bool(true), f.Waveform, proto.String("audio/ogg; codecs=opus")
		}
		return &waE2E.Message{AudioMessage: m}
	}
	m := &waE2E.Message{DocumentMessage: &waE2E.DocumentMessage{
		URL: link, DirectPath: path, MediaKey: up.MediaKey, FileEncSHA256: up.FileEncSHA256, FileSHA256: up.FileSHA256, FileLength: size,
		Mimetype: mime, FileName: proto.String(f.name()), Title: proto.String(f.name()), Caption: text(caption), ContextInfo: quote,
	}}
	if caption != "" {
		return &waE2E.Message{DocumentWithCaptionMessage: &waE2E.FutureProofMessage{Message: m}}
	}
	return m
}

// uploadAllowed is whether Discord's answer names a place files may go: its storage, or the API itself.
func (api *discordAPI) uploadAllowed(raw string) bool {
	u, err := url.Parse(raw)
	if err != nil {
		return false
	}
	if base, err := url.Parse(api.base); err == nil && u.Scheme == base.Scheme && u.Host == base.Host {
		return true
	}
	return u.Scheme == "https" && u.Port() == "" && strings.HasSuffix(strings.ToLower(u.Hostname()), ".storage.googleapis.com")
}

// upload hands files to Discord's storage and returns what a message needs to show them.
func (api *discordAPI) upload(ctx context.Context, chat string, files []outFile) ([]map[string]any, error) {
	ask := make([]map[string]any, 0, len(files))
	for i, f := range files {
		ask = append(ask, map[string]any{"filename": f.name(), "file_size": f.Size, "id": strconv.Itoa(i), "is_clip": false})
	}
	var places struct {
		Attachments []struct {
			ID   flexID `json:"id"`
			URL  string `json:"upload_url"`
			Name string `json:"upload_filename"`
		} `json:"attachments"`
	}
	if err := api.do(ctx, http.MethodPost, "/channels/"+chat+"/attachments", map[string]any{"files": ask}, &places); err != nil {
		return nil, err
	}
	out := make([]map[string]any, 0, len(files))
	for i, f := range files {
		id := strconv.Itoa(i)
		sent := false
		for _, place := range places.Attachments {
			if string(place.ID) != id {
				continue
			}
			if !api.uploadAllowed(place.URL) {
				break
			}
			if err := api.put(ctx, place.URL, f); err != nil {
				return nil, err
			}
			item := map[string]any{"id": id, "filename": f.name(), "uploaded_filename": place.Name}
			if f.Kind == "voice" {
				item["filename"], item["duration_secs"], item["waveform"] = "voice-message.ogg", max(f.Seconds, 1), louder(f.Waveform)
			}
			out, sent = append(out, item), true
			break
		}
		if !sent {
			return nil, fail("uploadFailed", "Discord did not take the file.")
		}
	}
	return out, nil
}

// louder turns a waveform of 0 to 100 into Discord's 0 to 255.
func louder(wave []byte) []byte {
	out := make([]byte, len(wave))
	for i, v := range wave {
		out[i] = byte(min(int(v), 100) * 255 / 100)
	}
	return out
}

// put sends one file; the link carries its own permission, so the account's token stays out.
func (api *discordAPI) put(ctx context.Context, link string, f outFile) error {
	file, err := f.open()
	if err != nil {
		return err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPut, link, io.NopCloser(file))
	if err != nil {
		return err
	}
	req.ContentLength = info.Size()
	req.Header.Set("Content-Type", "application/octet-stream")
	req.Header.Set("User-Agent", discordUserAgent)
	client := &http.Client{Transport: api.client.Transport, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req)
	if err != nil {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		return fail("unreachable", "Dar could not reach Discord.")
	}
	defer resp.Body.Close()
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 1<<16))
	if resp.StatusCode >= 300 {
		return fail("uploadFailed", "Discord did not take the file.")
	}
	return nil
}
