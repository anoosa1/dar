package main

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"google.golang.org/protobuf/proto"
)

const testFolder = "00000000-0000-4000-8000-00000000000a.out"

func stagedFile(t *testing.T, content string) string {
	t.Helper()
	root := t.TempDir()
	t.Setenv("DAR_CHAT_DOWNLOADS", root)
	if err := os.Mkdir(filepath.Join(root, testFolder), 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(root, testFolder, "0.part")
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestOnlyPreparedFilesAreRead(t *testing.T) {
	path := stagedFile(t, "x")
	file, err := outFile{Path: path}.open()
	if err != nil {
		t.Fatal(err)
	}
	file.Close()
	root := filepath.Dir(filepath.Dir(path))
	for _, bad := range []string{"", "/etc/passwd", filepath.Join(root, "0.part"), path + ".enc", filepath.Dir(path) + "/../../0.part"} {
		if file, err := (outFile{Path: bad}).open(); err == nil {
			file.Close()
			t.Fatalf("%q was opened", bad)
		}
	}
}

func TestDiscordFilesGoToItsStorageFirst(t *testing.T) {
	path := stagedFile(t, "sound")
	a, _ := newTestDiscord(t)
	var stored string
	var message map[string]any
	mux := http.NewServeMux()
	server := httptest.NewServer(mux)
	defer server.Close()
	place := server.URL + "/storage/1"
	mux.HandleFunc("POST /channels/911/attachments", func(w http.ResponseWriter, r *http.Request) {
		var ask struct {
			Files []struct {
				Filename string `json:"filename"`
				Size     int64  `json:"file_size"`
			} `json:"files"`
		}
		_ = json.NewDecoder(r.Body).Decode(&ask)
		if len(ask.Files) != 1 || ask.Files[0].Size != 5 || ask.Files[0].Filename != "a.ogg" {
			t.Errorf("asked %+v", ask)
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"attachments": []any{map[string]any{"id": 0, "upload_url": place, "upload_filename": "up/a.ogg"}}})
	})
	mux.HandleFunc("PUT /storage/1", func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "" || r.ContentLength != 5 {
			t.Errorf("upload headers %v, length %d", r.Header, r.ContentLength)
		}
		raw, _ := io.ReadAll(r.Body)
		stored = string(raw)
	})
	mux.HandleFunc("POST /channels/911/messages", func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewDecoder(r.Body).Decode(&message)
		_, _ = w.Write([]byte(`{"id":"1300000000000000009"}`))
	})
	a.api = newDiscordAPI(server.URL, "token")
	send := func(kind string) error {
		raw, _ := json.Marshal(map[string]any{"account": testAccount, "chat": "911", "text": "", "id": "1300000000000000008",
			"files": []outFile{{Path: path, Kind: kind, FileName: "a.ogg", Size: 5, Seconds: 3, Waveform: []byte{0, 50, 100}}}})
		_, err := a.bridge.dcSend(context.Background(), raw)
		return err
	}
	if err := send("voice"); err != nil {
		t.Fatal(err)
	}
	files, _ := message["attachments"].([]any)
	if stored != "sound" || message["flags"] != float64(8192) || len(files) != 1 {
		t.Fatalf("stored %q, message %+v", stored, message)
	}
	if f := files[0].(map[string]any); f["uploaded_filename"] != "up/a.ogg" || f["duration_secs"] != float64(3) || f["waveform"] != "AH//" {
		t.Fatalf("attachment %+v", f)
	}
	// A place outside Discord gets nothing.
	stored, place = "", "https://example.com/upload"
	if err := send("audio"); err == nil || stored != "" {
		t.Fatalf("sent to a foreign place: %v", err)
	}
}

func TestWhatsAppFilesBecomeMessages(t *testing.T) {
	up := whatsmeow.UploadResponse{URL: "https://mmg.whatsapp.net/x", DirectPath: "/x", MediaKey: []byte("key"), FileLength: 9}
	quote := &waE2E.ContextInfo{StanzaID: proto.String("Q")}
	for _, c := range []struct{ kind, shown string }{{"image", "image"}, {"video", "video"}, {"audio", "audio"}, {"voice", "voice"}, {"sticker", "sticker"}, {"document", "document"}} {
		msg := waFile(outFile{Kind: c.kind, Mime: "a/b", FileName: "f"}, up, "", quote)
		kind, _, _, ok := kindOf(msg)
		_, _, info, has := attachment(msg)
		if !ok || kind != c.shown || !has || info.Size != 9 || contextOf(msg).GetStanzaID() != "Q" {
			t.Fatalf("%s became %s %+v", c.kind, kind, msg)
		}
	}
	msg := waFile(outFile{Kind: "document", FileName: "a.pdf"}, up, "see this", nil).GetDocumentWithCaptionMessage().GetMessage()
	if _, text, name, _ := kindOf(msg); text != "see this" || name != "a.pdf" {
		t.Fatalf("document %+v", msg)
	}
}
