package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	waBinary "go.mau.fi/whatsmeow/binary"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

func direct(event map[string]any, chat string) []any {
	servers, _ := event["servers"].(map[string]any)
	chats, _ := servers[""].(map[string]any)
	list, _ := chats[chat].([]any)
	return list
}

func TestDirectCallRingsAndIsLogged(t *testing.T) {
	a, tp := newTestDiscord(t)
	ctx := context.Background()
	a.ready(ctx, json.RawMessage(voiceReady))
	say := func(event, data string) { a.dispatch(ctx, event, json.RawMessage(data)) }
	say("MESSAGE_CREATE", `{"id":"1300000000000000005","channel_id":"700","type":3,"content":"","author":{"id":"200","username":"lina"},"timestamp":"2026-12-01T10:00:00Z","call":{"participants":["200"],"ended_timestamp":null}}`)
	say("CALL_CREATE", `{"channel_id":"700","message_id":"1300000000000000005","region":"x","ringing":["100"],"voice_states":[{"user_id":"200","session_id":"s","channel_id":"700"}]}`)
	waitFor(t, "the ringing", func() bool { return len(tp.all("ring")) == 1 })
	if ring := tp.all("ring")[0]; ring["on"] != true || ring["name"] != "Lina K" || ring["chat"] != "700" || ring["sender"] != "200" {
		t.Fatalf("%+v", ring)
	}
	waitFor(t, "Lina in the call", func() bool { all := tp.all("voiceStates"); return len(direct(all[len(all)-1], "700")) == 1 })
	if n := len(tp.ingests("messages")); n != 0 {
		t.Fatalf("%d messages about a call that goes on", n)
	}
	say("CALL_UPDATE", `{"channel_id":"700","message_id":"1300000000000000005","region":"x","ringing":[]}`)
	waitFor(t, "silence", func() bool { return len(tp.all("ring")) == 2 })
	if ring := tp.all("ring")[1]; ring["on"] != false || ring["id"] != "700" {
		t.Fatalf("%+v", ring)
	}
	say("VOICE_STATE_UPDATE", `{"channel_id":null,"user_id":"200","session_id":"s"}`)
	say("CALL_DELETE", `{"channel_id":"700"}`)
	say("MESSAGE_UPDATE", `{"id":"1300000000000000005","channel_id":"700","call":{"participants":["200"],"ended_timestamp":"2026-12-01T10:00:40Z"}}`)
	waitFor(t, "the missed call", func() bool { return len(tp.ingests("messages")) == 1 })
	raw, _ := json.Marshal(tp.ingests("messages")[0]["messages"])
	if !strings.Contains(string(raw), "called. You missed it.") {
		t.Fatalf("%s", raw)
	}
	all := tp.all("voiceStates")
	if len(direct(all[len(all)-1], "700")) != 0 {
		t.Fatal("someone is still in the call")
	}
}

func TestCallsInWords(t *testing.T) {
	a, _ := newTestDiscord(t)
	a.ready(context.Background(), json.RawMessage(readyFixture))
	for _, c := range []struct{ author, people, ended, want string }{
		{"200", `["200","100"]`, `"2026-12-01T10:05:10Z"`, "started a call that lasted 5 min."},
		{"100", `["200","100"]`, `"2026-12-01T12:05:10Z"`, "started a call that lasted 2 h 5 min."},
		{"100", `["100"]`, `"2026-12-01T10:00:10Z"`, "called, but nobody answered."},
		{"200", `["200"]`, `"2026-12-01T10:00:10Z"`, "called. You missed it."},
		{"200", `["200"]`, `null`, ""},
	} {
		var m dcMessage
		if err := json.Unmarshal([]byte(`{"type":3,"author":{"id":"`+c.author+`"},"timestamp":"2026-12-01T10:00:00Z","call":{"participants":`+c.people+`,"ended_timestamp":`+c.ended+`}}`), &m); err != nil {
			t.Fatal(err)
		}
		if got := a.callText(&m); got != c.want {
			t.Errorf("%q, not %q", got, c.want)
		}
	}
}

func TestStartingADirectCallRingsTheOther(t *testing.T) {
	asked := make(chan string, 8)
	ringable := true
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked <- r.Method + " " + r.URL.Path
		if r.Method == http.MethodGet {
			_ = json.NewEncoder(w).Encode(map[string]any{"ringable": ringable})
			return
		}
		w.WriteHeader(http.StatusNoContent)
	}))
	defer api.Close()
	a, tp := newTestDiscord(t)
	f, gatewayURL, _ := newFakeDiscord(t, 0)
	a.bridge.discordURLs = discordURLs{api: api.URL, gateway: gatewayURL, voiceScheme: "ws"}
	a.start("token")
	t.Cleanup(a.stop)
	waitFor(t, "the account to connect", func() bool { _, ok := tp.event("connected"); return ok })
	ctx := context.Background()
	if err := a.voiceJoin(ctx, "700", false, false, false); err == nil {
		t.Fatal("answered a call that is over")
	}
	ringable = false
	if err := a.voiceJoin(ctx, "700", false, false, true); err == nil {
		t.Fatal("called someone who can't be called")
	}
	<-asked
	ringable = true
	if err := a.voiceJoin(ctx, "700", false, false, true); err != nil {
		t.Fatal(err)
	}
	if join := <-f.joins; join["guild_id"] != nil || join["channel_id"] != "700" {
		t.Fatalf("join %+v", join)
	}
	waitFor(t, "the call to connect", func() bool { return lastCall(tp)["state"] == "connected" })
	if call := lastCall(tp); call["serverId"] != "" || call["channelId"] != "700" {
		t.Fatalf("%+v", call)
	}
	f.mu.Lock()
	server := f.server
	f.mu.Unlock()
	if server != "700" {
		t.Fatalf("voice server for %q", server)
	}
	for _, want := range []string{"GET /channels/700/call", "POST /channels/700/call/ring"} {
		select {
		case got := <-asked:
			if got != want {
				t.Fatalf("%q, not %q", got, want)
			}
		case <-time.After(5 * time.Second):
			t.Fatalf("no %s", want)
		}
	}
	if _, err := a.bridge.dcCallDecline(ctx, json.RawMessage(`{"account":"`+testAccount+`","id":"701"}`)); err != nil {
		t.Fatal(err)
	}
	if got := <-asked; got != "POST /channels/701/call/stop-ringing" {
		t.Fatal(got)
	}
}

func TestWhatsAppCallRingsAndIsMissed(t *testing.T) {
	a, tp := testWhatsApp(t), newTestPeer(t)
	a.bridge = newBridge(tp.peer, newMemory(), stderrLog{module: "test", level: 3, mu: &sync.Mutex{}})
	caller := types.NewJID("15550004444", types.DefaultUserServer)
	meta := types.BasicCallMeta{From: caller, CallCreator: caller, CallID: "A1", Timestamp: time.Now()}
	offer := &waBinary.Node{Tag: "offer", Content: []waBinary.Node{{Tag: "audio"}, {Tag: "video"}}}
	a.handle(&events.CallOffer{BasicCallMeta: meta, Data: offer})
	waitFor(t, "the ringing", func() bool { return len(tp.all("ring")) == 1 })
	if ring := tp.all("ring")[0]; ring["on"] != true || ring["video"] != true || ring["chat"] != caller.String() || ring["name"] != "+15550004444" {
		t.Fatalf("%+v", ring)
	}
	a.handle(&events.CallTerminate{BasicCallMeta: meta, Reason: "timeout"})
	waitFor(t, "the missed call", func() bool { return len(tp.ingests("messages")) == 1 })
	if raw, _ := json.Marshal(tp.ingests("messages")[0]); !strings.Contains(string(raw), "Missed video call") {
		t.Fatalf("%s", raw)
	}
	// Taken on the phone: nothing was missed. An old offer does not ring.
	meta.CallID = "A2"
	a.handle(&events.CallOffer{BasicCallMeta: meta, Data: &waBinary.Node{Tag: "offer"}})
	a.handle(&events.CallTerminate{BasicCallMeta: meta, Reason: "accepted_elsewhere"})
	meta.CallID, meta.Timestamp = "A3", time.Now().Add(-time.Hour/2)
	a.handle(&events.CallOffer{BasicCallMeta: meta, Data: &waBinary.Node{Tag: "offer"}})
	waitFor(t, "the end", func() bool { return len(tp.all("ring")) == 4 })
	if n := len(tp.ingests("messages")); n != 1 {
		t.Fatalf("%d messages", n)
	}
	if ring := tp.all("ring")[3]; ring["on"] != false || ring["id"] != "A2" {
		t.Fatalf("%+v", ring)
	}
}
