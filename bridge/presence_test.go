package main

import (
	"context"
	"encoding/json"
	"testing"
)

func TestDiscordSaysWhoIsThere(t *testing.T) {
	a, tp := newTestDiscord(t)
	ctx := context.Background()
	a.ready(ctx, json.RawMessage(readyFixture))
	a.dispatch(ctx, "READY_SUPPLEMENTAL", json.RawMessage(`{"merged_presences":{"friends":[{"user_id":"200","status":"idle"},{"user_id":"999","status":"online"}]}}`))
	a.dispatch(ctx, "PRESENCE_UPDATE", json.RawMessage(`{"user":{"id":"200"},"status":"online"}`))
	waitFor(t, "both states", func() bool { return len(tp.all("presence")) == 2 })
	for i, state := range []string{"idle", "online"} {
		people := tp.all("presence")[i]["people"].([]any)
		if len(people) != 1 || people[0].(map[string]any)["chat"] != "700" || people[0].(map[string]any)["state"] != state {
			t.Fatalf("%d: %+v", i, people)
		}
	}
	a.dispatch(ctx, "TYPING_START", json.RawMessage(`{"channel_id":"911","guild_id":"900","user_id":"200","member":{"nick":"lina.k","user":{"id":"200","username":"lina"}}}`))
	a.dispatch(ctx, "TYPING_START", json.RawMessage(`{"channel_id":"911","guild_id":"900","user_id":"100"}`))
	a.dispatch(ctx, "TYPING_START", json.RawMessage(`{"channel_id":"700","user_id":"200"}`))
	waitFor(t, "typing", func() bool { return len(tp.all("typing")) == 2 })
	if first := tp.all("typing")[0]; first["name"] != "lina.k" || first["chat"] != "911" {
		t.Fatalf("%+v", first)
	}
}

func TestDiscordPicturesFollowTheirPeople(t *testing.T) {
	a, tp := newTestDiscord(t)
	ctx := context.Background()
	a.ready(ctx, json.RawMessage(readyFixture))
	a.api = newDiscordAPI(a.bridge.discordURLs.api, "")
	address := func(kind, id string) string {
		raw, _ := json.Marshal(map[string]any{"account": testAccount, "kind": kind, "id": id})
		result, err := a.bridge.dcAvatar(ctx, raw)
		if err != nil {
			t.Fatal(err)
		}
		return result.(map[string]any)["url"].(string)
	}
	if got := address("chat", "700"); got != "" {
		t.Fatalf("a picture nobody set: %s", got)
	}
	a.dispatch(ctx, "PRESENCE_UPDATE", json.RawMessage(`{"user":{"id":"200","username":"lina","global_name":"Lina K","avatar":"abc"},"status":"online"}`))
	want := "https://cdn.discordapp.com/avatars/200/abc.png?size=128"
	if got := address("chat", "700"); got != want {
		t.Fatalf("chat: %s", got)
	}
	if got := address("person", "200"); got != want {
		t.Fatalf("person: %s", got)
	}
	waitFor(t, "news of the picture", func() bool { return len(tp.all("picture")) == 2 })
}

func TestOnlineOnlyWhileOpen(t *testing.T) {
	a, _ := newTestDiscord(t)
	if p := a.presence(); p["status"] != "invisible" || p["afk"] != true {
		t.Fatalf("closed: %+v", p)
	}
	a.watching.set(true)
	if p := a.presence(); p["status"] != "online" || p["afk"] != false {
		t.Fatalf("open: %+v", p)
	}
	a.status = "dnd"
	if p := a.presence(); p["status"] != "dnd" {
		t.Fatalf("own choice: %+v", p)
	}
}
