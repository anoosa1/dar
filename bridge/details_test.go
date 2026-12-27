package main

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/store"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
)

func TestTextsNameWhomTheyMention(t *testing.T) {
	refs := []ref{{Kind: "user", ID: "1", Name: "Ann"}, {Kind: "user", ID: "2", Name: "Ann Lee"}, {Kind: "channel", ID: "3", Name: "general"}, {Kind: "emoji", ID: "4", Name: "party", Animated: true}, {Kind: "role", ID: "5", Name: "mods"}, {Kind: "everyone", ID: "everyone", Name: "everyone"}}
	got := marked("@Ann Lee and @Ann: see #general :party: @mods, @everyone é@Bob a:b", refs)
	if want := "<@2> and <@1>: see <#3> <a:party:4> <@&5>, @everyone é@Bob a:b"; got != want {
		t.Fatalf("got  %s\nwant %s", got, want)
	}
}

func testWhatsApp(t *testing.T) *account {
	s, _ := testStore(t)
	me, lid := types.NewJID("15550001111", types.DefaultUserServer), types.NewJID("99", types.HiddenUserServer)
	return &account{id: testAccount, container: &container{store: s}, client: &whatsmeow.Client{Store: &store.Device{ID: &me, LID: lid, PushName: "Me"}}}
}

func TestWhatsAppMentionsHaveNames(t *testing.T) {
	a, ctx := testWhatsApp(t), context.Background()
	if err := a.container.store.PutContactName(ctx, types.NewJID("15552223333", types.DefaultUserServer), "Lina", "Lina K"); err != nil {
		t.Fatal(err)
	}
	msg := &waE2E.Message{ExtendedTextMessage: &waE2E.ExtendedTextMessage{
		Text: proto.String("@15552223333 ask @99 about https://example.com"), MatchedText: proto.String("https://example.com"), Title: proto.String("Example"), JPEGThumbnail: []byte("jpeg"),
		ContextInfo: &waE2E.ContextInfo{MentionedJID: []string{"15552223333@s.whatsapp.net", "99@lid"}, IsForwarded: proto.Bool(true), ForwardingScore: proto.Uint32(6)},
	}}
	text, d := a.detailsOf(ctx, msg, textOf(msg))
	if text != "@Lina K ask @Me about https://example.com" || len(d.Refs) != 2 || d.Refs[0].ID != "15552223333@s.whatsapp.net" || !a.mentionsMe(d.Refs) || a.mentionsMe(d.Refs[:1]) {
		t.Fatalf("%q %+v", text, d.Refs)
	}
	if d.Forwarded != 6 || len(d.Cards) != 1 || d.Cards[0].Title != "Example" || string(d.Cards[0].Thumb) != "jpeg" {
		t.Fatalf("%+v", d)
	}
	back, jids := a.numbered(ctx, types.NewJID("15552223333", types.DefaultUserServer), text, d.Refs)
	if back != "@15552223333 ask @15550001111 about https://example.com" || len(jids) != 2 {
		t.Fatalf("%q %v", back, jids)
	}
}

func TestWhatsAppPollsPlacesAndContacts(t *testing.T) {
	a, ctx := testWhatsApp(t), context.Background()
	send := func(kind, text string, d details) (*waE2E.Message, string, details) {
		t.Helper()
		msg, err := a.waContent(sendParams{Kind: kind, Details: d}, text, nil)
		if err != nil {
			t.Fatal(err)
		}
		shown, title, _, ok := kindOf(msg)
		if !ok || shown != kind {
			t.Fatalf("%s became %s", kind, shown)
		}
		title, back := a.detailsOf(ctx, msg, title)
		return msg, title, back
	}
	msg, text, d := send("poll", "Lunch?", details{Poll: &poll{Max: 1, Options: []pollOption{{Text: "Pizza"}, {Text: "Salad"}}}})
	hash := sha256.Sum256([]byte("Salad"))
	if text != "Lunch?" || d.Poll.Max != 1 || len(d.Poll.Options) != 2 || len(msg.GetMessageContextInfo().GetMessageSecret()) != 32 {
		t.Fatalf("%q %+v", text, d.Poll)
	}
	if v := voteOf(&waE2E.PollVoteMessage{SelectedOptions: [][]byte{hash[:]}}); len(v.IDs) != 1 || v.IDs[0] != d.Poll.Options[1].ID {
		t.Fatalf("a vote for Salad is %+v", v)
	}
	if _, text, d = send("location", "Office", details{Place: &place{Lat: 24.7, Lon: 46.6, Address: "King Road"}}); text != "Office" || d.Place.Lat != 24.7 || d.Place.Address != "King Road" {
		t.Fatalf("%q %+v", text, d.Place)
	}
	if _, text, d = send("contact", "", details{People: []people{{Name: "Lee, Ann", Phones: []string{"+1 555 222 3333"}}}}); text != "Lee, Ann" || d.People[0].Phones[0] != "+15552223333" {
		t.Fatalf("%q %+v", text, d.People)
	}
	if _, _, d = send("contact", "2 contacts", details{People: []people{{Name: "A"}, {Name: "B"}}}); len(d.People) != 2 {
		t.Fatalf("%+v", d.People)
	}
	card := "BEGIN:VCARD\r\nFN:Ann\\, Lee\r\nitem1.TEL;waid=1555:+1 5\r\n 55\r\nTEL:0800 1\r\nEND:VCARD"
	if phones := vcardPhones(card); vcardName(card) != "Ann, Lee" || strings.Join(phones, "|") != "+1555|0800 1" {
		t.Fatalf("%q %q", vcardName(card), phones)
	}
	if _, err := a.waContent(sendParams{Kind: "poll", Details: details{Poll: &poll{}}}, "?", nil); err == nil {
		t.Fatal("a poll without answers was built")
	}
}

func TestCaptionsOfSentFilesCanChange(t *testing.T) {
	a, ctx := testWhatsApp(t), context.Background()
	a.kv = a.container.store.kv
	chat := types.NewJID("15552223333", types.DefaultUserServer)
	up := whatsmeow.UploadResponse{DirectPath: "/x", MediaKey: []byte("key"), FileLength: 9}
	a.rememberSent(ctx, chat, "M1", waFile(outFile{Kind: "document", FileName: "a.pdf"}, up, "old", nil))
	stored, ok, err := getJSON[storedMedia](ctx, a.kv, mediaName(chat.String(), "M1"))
	if err != nil || !ok || !stored.FromMe {
		t.Fatalf("%+v %v %v", stored, ok, err)
	}
	msg, err := stored.captioned("new", nil)
	doc := msg.GetDocumentWithCaptionMessage().GetMessage().GetDocumentMessage()
	if err != nil || doc.GetCaption() != "new" || doc.GetDirectPath() != "/x" || doc.GetFileName() != "a.pdf" {
		t.Fatalf("%+v %v", msg, err)
	}
}

func messagesOf(t *testing.T, tp *testPeer, kind string, n int) []dcMessageOut {
	t.Helper()
	waitFor(t, kind, func() bool { return len(tp.ingests(kind)) == n })
	raw, _ := json.Marshal(tp.ingests(kind)[n-1]["messages"])
	var out []dcMessageOut
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func TestDiscordDetails(t *testing.T) {
	a, tp := newTestDiscord(t)
	ctx := context.Background()
	a.ready(ctx, json.RawMessage(readyFixture))
	head := `{"id":"1300000000000000009","channel_id":"911","guild_id":"900","author":{"id":"200","username":"lina"},"timestamp":"2026-11-18T10:00:00+00:00","type":0,`
	embeds := `"embeds":[{"type":"article","title":"Story","description":"Short","url":"https://example.com/a","provider":{"name":"Example"},"thumbnail":{"url":"https://example.com/p.png","proxy_url":"https://images-ext-1.discordapp.net/external/p.png","width":10,"height":5}},
	  {"type":"gifv","url":"https://tenor.com/x","thumbnail":{"proxy_url":"https://evil.example/x.png"},"video":{"proxy_url":"https://images-ext-1.discordapp.net/external/x.mp4","width":4,"height":3}}]`

	a.dispatch(ctx, "MESSAGE_CREATE", json.RawMessage(head+`"content":"look <@&901> <a:party:55>","pinned":true,`+embeds+`}`))
	m := messagesOf(t, tp, "messages", 1)[0]
	if len(m.Details.Cards) != 2 || m.Details.Cards[0].Site != "Example" || !strings.HasSuffix(m.Details.Cards[0].Image, "/p.png") || m.Details.Cards[1].Kind != "gif" || m.Details.Cards[1].Image != "" || !m.Pinned {
		t.Fatalf("%+v", m.Details)
	}

	a.dispatch(ctx, "MESSAGE_CREATE", json.RawMessage(head+`"content":"","message_reference":{"type":1,"message_id":"5"},"message_snapshots":[{"message":{"content":"passed on","attachments":[{"id":"1","filename":"a.png","size":3,"url":"https://cdn.discordapp.com/a.png"}]}}]}`))
	if m = messagesOf(t, tp, "messages", 2)[0]; m.Text != "passed on" || m.Kind != "image" || m.Details.Forwarded != 1 || m.QuotedID != "" {
		t.Fatalf("%+v", m)
	}

	poll := `"poll":{"question":{"text":"Lunch?"},"allow_multiselect":false,"expiry":"2026-11-19T10:00:00+00:00","answers":[{"answer_id":1,"poll_media":{"text":"Pizza","emoji":{"name":"🍕"}}},{"answer_id":2,"poll_media":{"text":"Salad"}}],"results":{"is_finalized":false,"answer_counts":[{"id":2,"count":3,"me_voted":true}]}}`
	a.dispatch(ctx, "MESSAGE_CREATE", json.RawMessage(head+`"content":"",`+poll+`}`))
	if m = messagesOf(t, tp, "messages", 3)[0]; m.Kind != "poll" || m.Text != "Lunch?" || m.Details.Poll.Max != 1 || m.Details.Poll.Options[0].Text != "🍕 Pizza" || m.Details.Poll.Options[1].Count != 3 || !m.Details.Poll.Options[1].Me || m.Details.Poll.Ends == 0 {
		t.Fatalf("%+v", m.Details.Poll)
	}
	a.dispatch(ctx, "MESSAGE_POLL_VOTE_ADD", json.RawMessage(`{"user_id":"200","channel_id":"911","message_id":"1300000000000000009","answer_id":2}`))
	if m = messagesOf(t, tp, "changes", 1)[0]; m.Kind != "change" || m.Details.Vote.Delta != 1 || m.Details.Vote.IDs[0] != "2" || m.FromMe {
		t.Fatalf("%+v", m)
	}
	// Embeds arrive without an edit; an edit replaces the text first.
	a.dispatch(ctx, "MESSAGE_UPDATE", json.RawMessage(head+`"content":"x","embeds":[]}`))
	if list := messagesOf(t, tp, "changes", 2); len(list) != 1 || list[0].Details.Cards == nil {
		t.Fatalf("%+v", list)
	}
	a.dispatch(ctx, "MESSAGE_UPDATE", json.RawMessage(head+`"content":"y","edited_timestamp":"2026-11-18T10:01:00+00:00","pinned":false,`+embeds+`}`))
	if list := messagesOf(t, tp, "changes", 3); len(list) != 2 || list[0].Kind != "edit" || list[0].Text != "y" || len(list[1].Details.Cards) != 2 || *list[1].Details.Pinned {
		t.Fatalf("%+v", list)
	}
}

func TestDiscordSendsWhatDarWrites(t *testing.T) {
	a, _ := newTestDiscord(t)
	a.ready(context.Background(), json.RawMessage(readyFixture))
	var asked []string
	var body map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		body = nil
		_ = json.Unmarshal(raw, &body)
		asked = append(asked, r.Method+" "+r.URL.Path)
		if strings.HasPrefix(r.URL.Path, "/gifs/") {
			_, _ = w.Write([]byte(`[{"title":"cat","url":"https://tenor.com/cat","src":"//media.tenor.co/cat.mp4","width":4,"height":3},{"url":"http://plain","src":"https://x"}]`))
			return
		}
		_, _ = w.Write([]byte(`{"id":"1300000000000000009"}`))
	}))
	defer server.Close()
	a.api = newDiscordAPI(server.URL, "token")
	a.bridge.discord[testAccount] = a
	call := func(h handler, more map[string]any) any {
		t.Helper()
		params := map[string]any{"account": testAccount, "chat": "911", "id": "1300000000000000008"}
		for k, v := range more {
			params[k] = v
		}
		raw, _ := json.Marshal(params)
		out, err := h(context.Background(), raw)
		if err != nil {
			t.Fatal(err)
		}
		return out
	}
	call(a.bridge.dcSend, map[string]any{"text": "hi @Lina", "details": map[string]any{"refs": []ref{{Kind: "user", ID: "200", Name: "Lina"}}}})
	if body["content"] != "hi <@200>" {
		t.Fatalf("%+v", body)
	}
	call(a.bridge.dcSend, map[string]any{"text": "kept for retries", "forward": map[string]any{"chat": "912", "id": "77"}})
	if reference := body["message_reference"].(map[string]any); body["content"] != "" || reference["type"] != float64(1) || reference["message_id"] != "77" {
		t.Fatalf("%+v", body)
	}
	call(a.bridge.dcSend, map[string]any{"text": "Lunch?", "kind": "poll", "details": map[string]any{"poll": poll{Max: 1, Hours: 4, Options: []pollOption{{Text: "Pizza"}, {Text: "Salad"}}}}})
	if p := body["poll"].(map[string]any); p["duration"] != float64(4) || p["allow_multiselect"] != false || len(p["answers"].([]any)) != 2 {
		t.Fatalf("%+v", body)
	}
	call(a.bridge.dcSend, map[string]any{"text": "", "sticker": "66"})
	if ids := body["sticker_ids"].([]any); ids[0] != "66" {
		t.Fatalf("%+v", body)
	}
	call(a.bridge.dcVote, map[string]any{"answers": []string{"2"}})
	call(a.bridge.dcMark, map[string]any{"mark": "pin", "on": true})
	call(a.bridge.dcEdit, map[string]any{"text": "", "kind": "image"})
	gifs, _ := json.Marshal(call(a.bridge.dcGifs, map[string]any{"query": "cat"}))
	if !strings.Contains(string(gifs), "https://media.tenor.co/cat.mp4") || strings.Contains(string(gifs), "plain") {
		t.Fatalf("%s", gifs)
	}
	if got := strings.Join(asked[4:], ", "); got != "PUT /channels/911/polls/1300000000000000008/answers/@me, PUT /channels/911/messages/pins/1300000000000000008, PATCH /channels/911/messages/1300000000000000008, GET /gifs/search" {
		t.Fatal(got)
	}
	names, _ := json.Marshal(call(a.bridge.dcMentionable, map[string]any{"query": ""}))
	if !strings.Contains(string(names), `"name":"rules"`) || strings.Contains(string(names), "secret") {
		t.Fatalf("%s", names)
	}
}
