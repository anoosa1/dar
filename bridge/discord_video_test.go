package main

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/thomas-vilte/dave-go/codecs"
	daveframe "github.com/thomas-vilte/dave-go/frame"
)

func unit(kind byte, size int) []byte {
	return append([]byte{0x60 | kind}, bytes.Repeat([]byte{kind, 0x55, 0xaa}, size/3)...)
}

func annexB(units ...[]byte) []byte {
	var out []byte
	for _, u := range units {
		out = append(append(out, startCode...), u...)
	}
	return out
}

// packetize splits a picture as WebRTC does: small units together, large ones over packets.
func packetize(seq *uint16, ts uint32, picture []byte) []videoPacket {
	var out []videoPacket
	add := func(data []byte) {
		out = append(out, videoPacket{seq: *seq, ts: ts, data: data})
		*seq++
	}
	small := []byte{0x78}
	for _, u := range bytes.Split(picture, startCode)[1:] {
		if len(u) < 100 {
			small = append(binary.BigEndian.AppendUint16(small, uint16(len(u))), u...)
			continue
		}
		if len(small) > 1 {
			add(small)
			small = []byte{0x78}
		}
		for rest := u[1:]; len(rest) > 0; {
			n := min(len(rest), 1000)
			head := u[0] & 0x1f
			if len(rest) == len(u)-1 {
				head |= 0x80
			}
			if n == len(rest) {
				head |= 0x40
			}
			add(append([]byte{u[0]&0xe0 | 28, head}, rest[:n]...))
			rest = rest[n:]
		}
	}
	if len(small) > 1 {
		add(small)
	}
	out[len(out)-1].last = true
	return out
}

func TestPicturesAreJoinedFromPackets(t *testing.T) {
	key := annexB(unit(7, 12), unit(8, 6), unit(5, 3000))
	next := annexB(unit(1, 2400))
	if !isKeyFrame(key) || isKeyFrame(next) {
		t.Fatal("key frames are not told apart")
	}
	now := time.Now()
	seq := uint16(65533) // the numbers begin anew in the middle
	packets := append(packetize(&seq, 90, key), packetize(&seq, 180, next)...)

	in := newVideoIn()
	var got [][]byte
	for _, p := range packets {
		frames, missing := in.push(p, now)
		if len(missing) > 0 {
			t.Fatal("nothing was missing")
		}
		got = append(got, frames...)
	}
	if len(got) != 2 || !bytes.Equal(got[0], key) || !bytes.Equal(got[1], next) {
		t.Fatalf("%d pictures", len(got))
	}

	// One packet is late: it is asked for once, and nothing is lost.
	in, got = newVideoIn(), nil
	asked := 0
	for _, i := range []int{0, 2, 3, 1, 4, 5, 6, 7}[:len(packets)] {
		frames, missing := in.push(packets[i], now)
		if len(missing) > 0 && missing[0] != packets[1].seq {
			t.Fatalf("asked for %v", missing)
		}
		asked += len(missing)
		got = append(got, frames...)
	}
	if asked != 1 || len(got) != 2 || !bytes.Equal(got[0], key) {
		t.Fatalf("asked %d times, %d pictures", asked, len(got))
	}

	// One never comes: its picture is left out, and a complete one is needed next.
	in, got = newVideoIn(), nil
	in.needKey = false
	for i, p := range packets {
		if i == 1 {
			continue
		}
		frames, _ := in.push(p, now.Add(time.Duration(i)*gapWait))
		got = append(got, frames...)
	}
	if len(got) != 1 || !bytes.Equal(got[0], next) || !in.needKey {
		t.Fatalf("%d pictures, key %v", len(got), in.needKey)
	}
	for _, bad := range [][]byte{{0x78, 0, 9, 1}, {0x78, 0}, {0x7c, 0x05, 1}, {0x7f, 1}, {0x60}} {
		if newVideoIn().unpack(bad) {
			t.Fatalf("% x was taken", bad)
		}
	}
}

// What DAVE encrypted must come out of the packets byte for byte, or it can't be decrypted.
func TestEncryptedPicturesSurvivePackets(t *testing.T) {
	picture := annexB(unit(7, 12), unit(8, 6), unit(5, 3000))
	ranges, err := codecs.UnencryptedRanges(codecs.CodecH264, picture)
	if err != nil || len(ranges) == 0 {
		t.Fatal(err)
	}
	secret := bytes.Repeat([]byte{3}, 16)
	sealed, err := daveframe.Encrypt(daveframe.EncryptParams{Plaintext: picture, Key: secret, TruncatedNonce: 9, UnencryptedRanges: ranges})
	if err != nil {
		t.Fatal(err)
	}
	in, seq := newVideoIn(), uint16(1)
	var got [][]byte
	for _, p := range packetize(&seq, 1, sealed) {
		frames, _ := in.push(p, time.Now())
		got = append(got, frames...)
	}
	if len(got) != 1 {
		t.Fatalf("%d pictures", len(got))
	}
	plain, _, err := daveframe.Decrypt(daveframe.DecryptParams{Ciphertext: got[0], Key: secret})
	if err != nil || !bytes.Equal(plain, picture) {
		t.Fatal("the picture changed on the way", err)
	}
}

// tell sends one message as the voice server.
func (f *fakeVoice) tell(op int, d any) {
	f.mu.Lock()
	ws := f.ws
	f.mu.Unlock()
	raw, _ := json.Marshal(map[string]any{"op": op, "d": d})
	_ = ws.Write(context.Background(), websocket.MessageText, raw)
}

func (f *fakeVoice) last(op int) map[string]any {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.said[op]
}

func (f *fakeVoice) sendVideo(ssrc uint32, packets []videoPacket) {
	f.send(rtpPayloadH264, ssrc, packets)
}

func (f *fakeVoice) send(payload byte, ssrc uint32, packets []videoPacket) {
	f.mu.Lock()
	client := f.client
	f.mu.Unlock()
	aead := f.gcm()
	for _, p := range packets {
		header := []byte{0x80, payload}
		if p.last {
			header[1] |= 0x80
		}
		header = binary.BigEndian.AppendUint16(header, p.seq)
		header = binary.BigEndian.AppendUint32(header, p.ts)
		header = binary.BigEndian.AppendUint32(header, ssrc)
		nonce := make([]byte, 12)
		binary.BigEndian.PutUint32(nonce, uint32(p.seq)+1000)
		sealed := aead.Seal(header, nonce, p.data, header[:12:12])
		_, _ = f.udp.WriteToUDP(append(sealed, nonce[:4]...), client)
	}
}

// feedback waits for an RTCP message and returns it in the clear.
func (f *fakeVoice) feedback(t *testing.T, kind byte) []byte {
	t.Helper()
	end := time.After(5 * time.Second)
	for {
		select {
		case p := <-f.packets:
			if len(p) < 28 || p[1] != kind {
				continue
			}
			nonce := make([]byte, 12)
			copy(nonce, p[len(p)-4:])
			plain, err := f.gcm().Open(nil, nonce, p[8:len(p)-4], p[:8])
			if err != nil {
				t.Fatal(err)
			}
			return append(append([]byte(nil), p[:8]...), plain...)
		case <-end:
			t.Fatalf("no RTCP message %d", kind)
		}
	}
}

func TestCameraIsWatched(t *testing.T) {
	a, tp, f := startVoiceAccount(t, 0)
	waitFor(t, "that nothing is sent", func() bool { return f.last(12) != nil })
	if said := f.last(12); said["video_ssrc"] != float64(0) {
		t.Fatalf("%+v", said)
	}
	a.dispatch(context.Background(), "VOICE_STATE_UPDATE", json.RawMessage(`{"guild_id":"900","channel_id":"921","user_id":"200","session_id":"x","self_video":true}`))
	f.tell(12, map[string]any{"user_id": "200", "audio_ssrc": 99, "video_ssrc": 100,
		"streams": []map[string]any{{"ssrc": 100, "rtx_ssrc": 101, "rid": "100", "quality": 100, "active": true}}})
	waitFor(t, "that it is not wanted yet", func() bool { return f.last(15) != nil })
	if want := f.last(15); want["100"] != float64(0) || want["any"] != float64(100) {
		t.Fatalf("%+v", want)
	}
	picture := annexB(unit(7, 12), unit(8, 6), unit(5, 3000))
	seq := uint16(10)
	f.sendVideo(100, packetize(&seq, 90, picture))
	// Sound sent after it says when the picture has been left out.
	f.send(rtpPayloadOpus, 99, []videoPacket{{seq: 1, ts: 960, data: []byte{0x78, 9, 9, 9}}})
	waitFor(t, "the sound", func() bool { return len(tp.all("voiceAudio")) == 1 })

	if err := a.call.show(context.Background(), watched{User: "200"}, true); err != nil {
		t.Fatal(err)
	}
	waitFor(t, "that it is wanted", func() bool { return f.last(15)["100"] == float64(100) })
	waitFor(t, "the page to hear of it", func() bool { return len(lastCall(tp)["watching"].([]any)) == 1 })
	// A picture that needs others is not shown; a complete one is asked for.
	f.sendVideo(100, packetize(&seq, 180, annexB(unit(1, 600))))
	if ask := f.feedback(t, 206); ask[0] != 0x81 || binary.BigEndian.Uint32(ask[8:]) != 100 || binary.BigEndian.Uint32(ask[4:]) != 7 {
		t.Fatalf("% x", ask)
	}
	packets := packetize(&seq, 270, picture)
	f.sendVideo(100, packets[:1])
	f.sendVideo(100, packets[2:])
	if ask := f.feedback(t, 205); binary.BigEndian.Uint16(ask[12:]) != packets[1].seq {
		t.Fatalf("% x", ask)
	}
	f.sendVideo(100, packets[1:2])
	waitFor(t, "the picture", func() bool { return len(tp.all("voiceVideo")) == 1 })
	got := tp.all("voiceVideo")[0]
	var data []byte
	raw, _ := json.Marshal(got["data"])
	_ = json.Unmarshal(raw, &data)
	if got["user"] != "200" || got["key"] != true || got["screen"] != false || !bytes.Equal(data, picture) {
		t.Fatalf("%v %v %d bytes", got["user"], got["key"], len(data))
	}

	// The camera is turned off, which ends watching it.
	a.dispatch(context.Background(), "VOICE_STATE_UPDATE", json.RawMessage(`{"guild_id":"900","channel_id":"921","user_id":"200","session_id":"x","self_video":false}`))
	waitFor(t, "watching to end", func() bool { return len(lastCall(tp)["watching"].([]any)) == 0 })
	waitFor(t, "that it is not wanted", func() bool { return f.last(15)["100"] == float64(0) })
}

func TestScreenIsWatchedOnItsOwnServer(t *testing.T) {
	a, tp, f := startVoiceAccount(t, 0)
	call := a.call
	if err := call.show(context.Background(), watched{User: "200", Screen: true}, true); err != nil {
		t.Fatal(err)
	}
	if ask := <-f.streams; ask["stream_key"] != "guild:900:921:200" {
		t.Fatalf("%+v", ask)
	}
	waitFor(t, "the screen's server", func() bool {
		f.mu.Lock()
		defer f.mu.Unlock()
		return f.server == "5001"
	})
	if streamGroup("5001") != 5000 {
		t.Fatal("the group of a screen")
	}
	waitFor(t, "the connection", func() bool {
		call.mu.Lock()
		defer call.mu.Unlock()
		conn := call.screens["200"].connection()
		return conn != nil && conn.ssrc != 0
	})
	f.tell(12, map[string]any{"user_id": "200", "audio_ssrc": 99, "video_ssrc": 100, "streams": []any{}})
	waitFor(t, "that it is wanted", func() bool { return f.last(15)["100"] == float64(100) })
	picture := annexB(unit(7, 12), unit(8, 6), unit(5, 3000))
	seq := uint16(10)
	f.sendVideo(100, packetize(&seq, 90, picture))
	waitFor(t, "the picture", func() bool { return len(tp.all("voiceVideo")) == 1 })
	if got := tp.all("voiceVideo")[0]; got["screen"] != true || got["user"] != "200" {
		t.Fatalf("%+v", got["user"])
	}
	if state := lastCall(tp)["state"]; state != "connected" {
		t.Fatalf("the call is %v", state)
	}
	// Discord ends it, and says why.
	a.dispatch(context.Background(), "STREAM_DELETE", json.RawMessage(`{"stream_key":"guild:900:921:200","reason":"stream_full"}`))
	waitFor(t, "watching to end", func() bool { return len(lastCall(tp)["watching"].([]any)) == 0 })
	waitFor(t, "the reason", func() bool { return len(tp.all("voiceNotice")) == 1 })
	if a.call != call {
		t.Fatal("the call ended with the screen")
	}
}
