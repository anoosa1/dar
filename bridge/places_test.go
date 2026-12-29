package main

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
	"google.golang.org/protobuf/proto"
)

func TestInviteLinks(t *testing.T) {
	for text, want := range map[string]string{
		"https://chat.whatsapp.com/AbCdEfGhIjKlMnOp":         "AbCdEfGhIjKlMnOp",
		" chat.whatsapp.com/invite/AbCdEfGhIjKlMnOp?mode=x ": "AbCdEfGhIjKlMnOp",
		"AbCdEfGhIjKlMnOp":           "AbCdEfGhIjKlMnOp",
		"https://example.com/AbCdEf": "",
		"":                           "",
	} {
		if got, _ := inviteCode(text); got != want {
			t.Errorf("%q: %q", text, got)
		}
	}
}

func TestMessagesDisappearAndStatusLastsADay(t *testing.T) {
	a, ctx := testWhatsApp(t), context.Background()
	a.kv = a.container.store.kv
	anna := types.NewJID("15552223333", types.DefaultUserServer)
	event := func(chat types.JID, at time.Time, msg *waE2E.Message) *events.Message {
		return &events.Message{Message: msg, Info: types.MessageInfo{ID: "M", Timestamp: at, MessageSource: types.MessageSource{Chat: chat, Sender: anna}}}
	}
	text := func(seconds uint32) *waE2E.Message {
		return &waE2E.Message{ExtendedTextMessage: &waE2E.ExtendedTextMessage{Text: proto.String("Hi"), ContextInfo: &waE2E.ContextInfo{Expiration: proto.Uint32(seconds)}}}
	}
	now := time.Now().Truncate(time.Second)
	// The chat's timer is learned from what others write.
	out, ok := a.convert(ctx, event(anna, now, text(86400)), "")
	if !ok || out.Details == nil || out.Details.Expires != now.Add(24*time.Hour).UnixMilli() || a.timer(ctx, anna) != 86400 {
		t.Fatalf("%v %+v %d", ok, out.Details, a.timer(ctx, anna))
	}
	// An old message says nothing about the timer now, and one that is over is not kept.
	if _, ok = a.convert(ctx, event(anna, now.Add(-48*time.Hour), text(604800)), ""); !ok || a.timer(ctx, anna) != 86400 {
		t.Fatal("an old message changed the timer")
	}
	if _, ok = a.convert(ctx, event(anna, now.Add(-48*time.Hour), text(86400)), ""); ok {
		t.Fatal("a message that has disappeared was kept")
	}
	off := &waE2E.Message{ProtocolMessage: &waE2E.ProtocolMessage{Type: waE2E.ProtocolMessage_EPHEMERAL_SETTING.Enum(), EphemeralExpiration: proto.Uint32(0)}}
	if _, ok = a.convert(ctx, event(anna, now, off), ""); ok || a.timer(ctx, anna) != 0 {
		t.Fatal("the timer was not turned off")
	}
	out, ok = a.convert(ctx, event(types.StatusBroadcastJID, now, &waE2E.Message{Conversation: proto.String("At the sea")}), "")
	if !ok || out.Chat != "status@broadcast" || out.SenderName == "" || out.Details.Expires != now.Add(24*time.Hour).UnixMilli() {
		t.Fatalf("%v %+v", ok, out)
	}
	if kindOfChat(types.StatusBroadcastJID) != "status" || !skipChat(types.NewJID("123", types.BroadcastServer)) {
		t.Fatal("broadcast lists are not chats")
	}
}

// discordPlaces is an account in a server with a channel, a forum and a followed thread.
func discordPlaces(t *testing.T, handle http.HandlerFunc) (*dcAccount, *testPeer) {
	server := httptest.NewServer(handle)
	t.Cleanup(server.Close)
	a, tp := newTestDiscord(t)
	a.api = newDiscordAPI(server.URL, "token")
	a.bridge.discord[a.id] = a
	a.ready(context.Background(), json.RawMessage(`{"user":{"id":"100","username":"me"},"users":[{"id":"200","username":"ann"},{"id":"300","username":"bo"}],
		"guilds":[{"id":"900","name":"Club","roles":[{"id":"900","permissions":"1024"},{"id":"901","name":"Staff","permissions":"0"}],
			"channels":[{"id":"10","type":4,"name":"Talk","position":1},{"id":"11","type":0,"name":"general","parent_id":"10","position":1},{"id":"12","type":15,"name":"ideas","parent_id":"10","position":2},
				{"id":"13","type":0,"name":"secret","permission_overwrites":[{"id":"900","type":0,"deny":"1024","allow":"0"}]}],
			"threads":[{"id":"50","type":11,"name":"Lunch","parent_id":"11"},{"id":"51","type":11,"name":"Hidden","parent_id":"13"}]}],
		"relationships":[{"id":"200","type":3},{"id":"300","type":2}],
		"user_guild_settings":[{"guild_id":"900","message_notifications":1,"suppress_everyone":true}]}`))
	return a, tp
}

func ask(t *testing.T, h handler, params map[string]any) map[string]any {
	t.Helper()
	params["account"] = testAccount
	raw, _ := json.Marshal(params)
	result, err := h(context.Background(), raw)
	if err != nil {
		t.Fatalf("%v: %v", params, err)
	}
	raw, _ = json.Marshal(result)
	var out map[string]any
	_ = json.Unmarshal(raw, &out)
	return out
}

func TestDiscordThreadsAndForums(t *testing.T) {
	var last, body string
	a, tp := discordPlaces(t, func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		last, body = r.Method+" "+r.URL.Path, string(raw)
		switch {
		case r.URL.Path == "/channels/12/threads/search" && r.URL.Query().Get("archived") == "false":
			_, _ = io.WriteString(w, `{"threads":[{"id":"60","type":11,"name":"A dark theme","owner_id":"200","message_count":3}],"has_more":false,"first_messages":[{"id":"60","channel_id":"60","content":"**Please**","author":{"id":"200","username":"ann"}}]}`)
		case r.URL.Path == "/channels/12/threads/search":
			_, _ = io.WriteString(w, `{"threads":[{"id":"61","type":11,"name":"Old","thread_metadata":{"archived":true}}],"has_more":true}`)
		case r.URL.Path == "/channels/12/threads" || r.URL.Path == "/channels/60":
			_, _ = io.WriteString(w, `{"id":"60","type":11,"name":"A dark theme","parent_id":"12","guild_id":"900"}`)
		default:
			w.WriteHeader(http.StatusNoContent)
		}
	})
	chats := func() map[string]map[string]any {
		sent := tp.ingests("channels")
		out := map[string]map[string]any{}
		for _, c := range sent[len(sent)-1]["chats"].([]any) {
			chat := c.(map[string]any)
			out[chat["id"].(string)] = chat
		}
		return out
	}
	known := chats()
	if len(known) != 3 || known["12"]["kind"] != "forum" || known["50"]["kind"] != "thread" || known["50"]["topic"] != "#general" || known["50"]["section"] != "Talk" {
		t.Fatalf("%+v", known)
	}
	if !strings.HasPrefix(known["50"]["order"].(string), known["11"]["order"].(string)+"/") {
		t.Fatal("a thread stands below its channel")
	}
	posts := ask(t, a.bridge.dcLook, map[string]any{"action": "posts", "chat": "12"})
	items := posts["items"].([]any)
	if first := items[0].(map[string]any); len(items) != 2 || first["text"] != "**Please**" || first["author"] != "ann" || posts["more"] != true {
		t.Fatalf("%+v", posts)
	}
	if got := ask(t, a.bridge.dcManage, map[string]any{"action": "openThread", "chat": "60"}); got["chat"] != "60" || last != "GET /channels/60" || chats()["60"]["topic"] != "#ideas" {
		t.Fatalf("%v %s", got, last)
	}
	ask(t, a.bridge.dcManage, map[string]any{"action": "createPost", "chat": "12", "name": "A dark theme", "text": "Please"})
	if last != "POST /channels/12/threads" || !strings.Contains(body, `"message":{"content":"Please"}`) {
		t.Fatalf("%s %s", last, body)
	}
	// Followed threads are there again after a restart, also when Discord has archived them.
	kept, _, _ := getJSON[[]dcChannel](context.Background(), a.kv, keyDiscordThreads)
	if len(kept) != 3 {
		t.Fatalf("%+v", kept)
	}
	ask(t, a.bridge.dcManage, map[string]any{"action": "leaveThread", "chat": "60"})
	if _, there := chats()["60"]; there || last != "DELETE /channels/60/thread-members/@me" {
		t.Fatal("the thread was not left", last)
	}
	// Threads the account is not in are not followed by themselves.
	a.threadEvent(context.Background(), "THREAD_CREATE", json.RawMessage(`{"id":"70","type":11,"name":"Other","parent_id":"11","guild_id":"900","owner_id":"200"}`))
	if _, there := chats()["70"]; there {
		t.Fatal("a stranger's thread")
	}
	a.threadEvent(context.Background(), "THREAD_CREATE", json.RawMessage(`{"id":"71","type":11,"name":"Mine","parent_id":"11","guild_id":"900","owner_id":"200","member":{}}`))
	if _, there := chats()["71"]; !there {
		t.Fatal("a thread the account was added to")
	}
}

func TestDiscordPeopleAndSettings(t *testing.T) {
	var last, body string
	a, _ := discordPlaces(t, func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		last, body = r.Method+" "+r.URL.RequestURI(), string(raw)
		switch {
		case strings.HasPrefix(r.URL.Path, "/users/200/profile"):
			_, _ = io.WriteString(w, `{"user":{"id":"200","username":"ann","global_name":"Ann"},"user_profile":{"bio":"Hello","pronouns":"she/her"},"guild_member":{"roles":["901"],"joined_at":"2025-01-02T03:04:05+00:00"},"mutual_guilds":[{"id":"900"}],"mutual_friends_count":2}`)
		case r.URL.Path == "/guilds/900/messages/search":
			_, _ = io.WriteString(w, `{"total_results":40,"messages":[[{"id":"5","channel_id":"11","content":"no"},{"id":"6","channel_id":"11","content":"Pizza today","author":{"id":"200","username":"ann"}}]]}`)
		default:
			w.WriteHeader(http.StatusNoContent)
		}
	})
	b := a.bridge
	requests := ask(t, b.dcLook, map[string]any{"action": "requests"})
	if in := requests["incoming"].([]any); len(in) != 1 || in[0].(map[string]any)["name"] != "ann" || len(requests["blocked"].([]any)) != 1 {
		t.Fatalf("%+v", requests)
	}
	profile := ask(t, b.dcLook, map[string]any{"action": "profile", "user": "200", "server": "900"})
	if profile["bio"] != "Hello" || profile["relation"] != "incoming" || profile["roles"].([]any)[0] != "Staff" || profile["servers"].([]any)[0] != "Club" {
		t.Fatalf("%+v", profile)
	}
	ask(t, b.dcManage, map[string]any{"action": "acceptFriend", "user": "200"})
	if last != "PUT /users/@me/relationships/200" {
		t.Fatal(last)
	}
	ask(t, b.dcManage, map[string]any{"action": "addFriend", "name": "@cleo"})
	if last != "POST /users/@me/relationships" || !strings.Contains(body, `"username":"cleo"`) {
		t.Fatal(last, body)
	}
	settings := ask(t, b.dcLook, map[string]any{"action": "serverSettings", "server": "900"})
	if settings["notify"] != "mentions" || settings["quietEveryone"] != true {
		t.Fatalf("%+v", settings)
	}
	ask(t, b.dcManage, map[string]any{"action": "serverSettings", "server": "900", "notify": "none", "seconds": 3600})
	if last != "PATCH /users/@me/guilds/900/settings" || !strings.Contains(body, `"message_notifications":2`) || !strings.Contains(body, `"muted":true`) {
		t.Fatal(last, body)
	}
	found := ask(t, b.dcLook, map[string]any{"action": "search", "server": "900", "text": "pizza"})
	hit := found["items"].([]any)[0].(map[string]any)
	if hit["name"] != "general" || hit["message"].(map[string]any)["text"] != "Pizza today" || found["more"] != true {
		t.Fatalf("%+v", found)
	}
	a.mu.Lock()
	list := a.readList(a.guilds["900"], json.RawMessage(`{"guild_id":"900","member_count":9,"online_count":2,"groups":[{"id":"901","count":1},{"id":"offline","count":8}],
		"ops":[{"op":"SYNC","range":[0,99],"items":[{"group":{"id":"901"}},{"member":{"user":{"id":"200","username":"ann"},"nick":"Annie","presence":{"status":"idle"}}},{"group":{"id":"offline"}},{"member":{"user":{"id":"300","username":"bo"}}}]}]}`))
	a.mu.Unlock()
	raw, _ := json.Marshal(list)
	want := `{"groups":[{"name":"Staff","count":1,"people":[{"id":"200","name":"Annie","state":"idle"}]},{"name":"Offline","count":8,"people":[{"id":"300","name":"bo"}]}],"online":2,"total":9}`
	if string(raw) != want {
		t.Fatalf("%s", raw)
	}
}
