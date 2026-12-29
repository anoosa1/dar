package main

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"sync"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

// Who is online or typing, and people's pictures. Nothing here is stored: it goes to the pages
// that are open. The account itself is online only while the runtime says that Dar is open.

type presenceParams struct {
	Account string `json:"account"`
	Chat    string `json:"chat"`
	On      bool   `json:"on"`
	Voice   bool   `json:"voice"`
	// ID is whose picture is wanted; Kind is chat, person or server.
	ID   string `json:"id"`
	Kind string `json:"kind"`
}

// watching is whether the account is shown online, and the chats that are open in Dar. Both
// are said again after a new connection.
type watching struct {
	mu     sync.Mutex
	online bool
	chats  []string
}

const watchedChats = 50

func (w *watching) set(online bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.online = online
}

func (w *watching) add(chat string) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if contains(w.chats, chat) {
		return
	}
	if w.chats = append(w.chats, chat); len(w.chats) > watchedChats {
		w.chats = w.chats[1:]
	}
}

func (w *watching) get() (bool, []string) {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.online, append([]string(nil), w.chats...)
}

// ---- WhatsApp ----

func (b *bridge) presenceTarget(raw json.RawMessage) (*account, presenceParams, types.JID, error) {
	p, err := decode[presenceParams](raw)
	if err != nil {
		return nil, p, types.EmptyJID, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, p, types.EmptyJID, err
	}
	id := p.Chat
	if id == "" {
		id = p.ID
	}
	if id == "" {
		return a, p, types.EmptyJID, nil
	}
	jid, err := types.ParseJID(id)
	if err != nil {
		return nil, p, jid, fail("invalidInput", "Unknown chat.")
	}
	return a, p, jid, nil
}

func (a *account) sayOnline(ctx context.Context, on bool) error {
	state := types.PresenceUnavailable
	if on {
		state = types.PresenceAvailable
	}
	return a.client.SendPresence(ctx, state)
}

// online shows the account as online, or no longer.
func (b *bridge) online(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, _, err := b.presenceTarget(raw)
	if err != nil {
		return nil, err
	}
	a.watching.set(p.On)
	if err = a.sayOnline(ctx, p.On); err != nil {
		return nil, fail("presenceFailed", "WhatsApp did not take the online state.")
	}
	return map[string]any{}, nil
}

// watch asks to hear when the other person of an open chat is online.
func (b *bridge) watch(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, err := b.presenceTarget(raw)
	if err != nil {
		return nil, err
	}
	if kindOfChat(chat) != "direct" || chat.IsEmpty() {
		return map[string]any{}, nil
	}
	a.watching.add(p.Chat)
	if err = a.client.SubscribePresence(ctx, chat); err != nil {
		return nil, fail("presenceFailed", "WhatsApp did not say who is online.")
	}
	return map[string]any{}, nil
}

func (b *bridge) typing(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, err := b.presenceTarget(raw)
	if err != nil {
		return nil, err
	}
	if chat.IsEmpty() {
		return nil, fail("invalidInput", "Unknown chat.")
	}
	state, media := types.ChatPresencePaused, types.ChatPresenceMediaText
	if p.On {
		state = types.ChatPresenceComposing
	}
	if p.Voice {
		media = types.ChatPresenceMediaAudio
	}
	if err = a.client.SendChatPresence(ctx, chat, state, media); err != nil {
		return nil, fail("presenceFailed", "WhatsApp did not take the typing state.")
	}
	return map[string]any{}, nil
}

// avatar says where a person's or group's picture is; an empty address means there is none.
func (b *bridge) avatar(ctx context.Context, raw json.RawMessage) (any, error) {
	a, _, jid, err := b.presenceTarget(raw)
	if err != nil {
		return nil, err
	}
	if jid.IsEmpty() || skipChat(jid) {
		return nil, fail("invalidInput", "Unknown chat.")
	}
	info, err := a.client.GetProfilePictureInfo(ctx, jid, &whatsmeow.GetProfilePictureParams{Preview: true})
	switch {
	case errors.Is(err, whatsmeow.ErrProfilePictureNotSet), errors.Is(err, whatsmeow.ErrProfilePictureUnauthorized):
		return map[string]any{"url": ""}, nil
	case err != nil:
		return nil, fail("pictureFailed", "WhatsApp did not give the picture.")
	case info == nil:
		return map[string]any{"url": ""}, nil
	}
	return map[string]any{"url": info.URL}, nil
}

// resumePresence repeats after a new connection what WhatsApp forgets with the old one.
func (a *account) resumePresence() {
	online, chats := a.watching.get()
	if !online {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()
	if a.sayOnline(ctx, true) != nil {
		return
	}
	for _, chat := range chats {
		if jid, err := types.ParseJID(chat); err == nil {
			_ = a.client.SubscribePresence(ctx, jid)
		}
	}
}

// presenceEvent passes on what WhatsApp says about people right now.
func (a *account) presenceEvent(ctx context.Context, raw any) {
	switch evt := raw.(type) {
	case *events.ChatPresence:
		if skipChat(evt.Chat) || evt.IsFromMe {
			return
		}
		chat, sender := a.normalize(ctx, evt.Chat, types.EmptyJID), a.normalize(ctx, evt.Sender, evt.SenderAlt)
		if kindOfChat(chat) == "direct" {
			chat = sender
		}
		a.emit("typing", map[string]any{"chat": chat.String(), "sender": sender.String(), "name": a.personName(ctx, sender, ""),
			"on": evt.State == types.ChatPresenceComposing, "voice": evt.Media == types.ChatPresenceMediaAudio})
	case *events.Presence:
		state, seen := "online", int64(0)
		if evt.Unavailable {
			state = "offline"
			if !evt.LastSeen.IsZero() {
				seen = evt.LastSeen.UnixMilli()
			}
		}
		a.emit("presence", map[string]any{"people": []any{map[string]any{"chat": a.normalize(ctx, evt.From, types.EmptyJID).String(), "state": state, "lastSeen": seen}}})
	case *events.Picture:
		a.emit("picture", map[string]any{"id": a.normalize(ctx, evt.JID, types.EmptyJID).String()})
	}
}

// ---- Discord ----

const (
	discordImages = "https://cdn.discordapp.com/"
	knownUsers    = 20000
)

// remember keeps who wrote a message, for their picture. Call with a.mu held.
func (a *dcAccount) remember(u dcUser) {
	if u.ID != "" && u.Username != "" && len(a.users) < knownUsers {
		a.users[u.ID] = u
	}
}

func discordImage(kind, id string, hash *string) string {
	if hash == nil || *hash == "" || !validSnowflake(id) {
		return ""
	}
	return discordImages + kind + "/" + id + "/" + *hash + ".png?size=128"
}

// other is the other person of a direct message.
func (c *dcChannel) other() string {
	if c.Type != channelDM {
		return ""
	}
	if len(c.RecipientIDs) == 1 {
		return c.RecipientIDs[0]
	}
	if len(c.Recipients) == 1 {
		return c.Recipients[0].ID
	}
	return ""
}

func (b *bridge) dcPresenceTarget(raw json.RawMessage) (*dcAccount, presenceParams, error) {
	p, err := decode[presenceParams](raw)
	if err != nil {
		return nil, p, err
	}
	a, err := b.discordRunning(p.Account)
	if err != nil {
		return nil, p, err
	}
	if p.Chat != "" && !validSnowflake(p.Chat) || p.ID != "" && !validSnowflake(p.ID) {
		return nil, p, fail("invalidInput", "Unknown chat.")
	}
	return a, p, nil
}

func (b *bridge) dcAvatar(_ context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcPresenceTarget(raw)
	if err != nil {
		return nil, err
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	url := ""
	person := func(id string) string { return discordImage("avatars", id, a.users[id].Avatar) }
	switch p.Kind {
	case "server":
		if g := a.guilds[p.ID]; g != nil {
			url = discordImage("icons", g.id, g.icon)
		}
	case "chat":
		if c := a.privates[p.ID]; c != nil && c.Type == channelGroupDM {
			url = discordImage("channel-icons", c.ID, c.Icon)
		} else if c != nil {
			url = person(c.other())
		}
	default:
		url = person(p.ID)
	}
	return map[string]any{"url": url}, nil
}

// presence is what the account's own session says about itself. Without a page of Dar open it
// is neither online nor in the way of notifications on the phone.
func (a *dcAccount) presence() map[string]any {
	online, _ := a.watching.get()
	status := "invisible"
	if online {
		a.mu.Lock()
		if status = a.status; status == "" {
			status = "online"
		}
		a.mu.Unlock()
	}
	return map[string]any{"status": status, "since": 0, "activities": []any{}, "afk": !online}
}

func (b *bridge) dcOnline(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcPresenceTarget(raw)
	if err != nil {
		return nil, err
	}
	a.watching.set(p.On)
	if g := a.gw.Load(); g != nil {
		err = g.send(ctx, 3, a.presence())
	}
	return map[string]any{}, err
}

// dcWatch asks to hear who types in an open server channel; direct messages say so anyway.
func (b *bridge) dcWatch(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcPresenceTarget(raw)
	if err != nil {
		return nil, err
	}
	a.mu.Lock()
	guild, private := a.guildOf(p.Chat), a.privates[p.Chat]
	a.mu.Unlock()
	if g := a.gw.Load(); private != nil && g != nil {
		// Whether a call is going on there.
		return map[string]any{}, g.send(ctx, 13, map[string]any{"channel_id": p.Chat})
	}
	if guild == "" {
		return map[string]any{}, nil
	}
	a.watching.add(guild)
	return map[string]any{}, a.follow(ctx, []string{guild})
}

func (a *dcAccount) follow(ctx context.Context, guilds []string) error {
	g := a.gw.Load()
	if g == nil || len(guilds) == 0 {
		return nil
	}
	wanted := map[string]any{}
	for _, id := range guilds {
		wanted[id] = map[string]any{"typing": true, "activities": false, "threads": false}
	}
	return g.send(ctx, 37, map[string]any{"subscriptions": wanted})
}

func (a *dcAccount) resumePresence(ctx context.Context) {
	g := a.gw.Load()
	if g == nil {
		return
	}
	_ = g.send(ctx, 3, a.presence())
	_, guilds := a.watching.get()
	_ = a.follow(ctx, guilds)
}

func (b *bridge) dcTyping(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcPresenceTarget(raw)
	if err != nil {
		return nil, err
	}
	// Discord forgets it after ten seconds; there is nothing to say when someone stops.
	if !p.On || p.Chat == "" {
		return map[string]any{}, nil
	}
	return map[string]any{}, a.api.do(ctx, http.MethodPost, "/channels/"+p.Chat+"/typing", nil, nil)
}

type dcPresence struct {
	UserID string          `json:"user_id"`
	User   json.RawMessage `json:"user"`
	Status string          `json:"status"`
}

// presences passes on the state of the people the account has direct messages with.
func (a *dcAccount) presences(list []dcPresence) {
	a.mu.Lock()
	chats := map[string]string{}
	for id, c := range a.privates {
		if other := c.other(); other != "" {
			chats[other] = id
		}
	}
	people, pictures := []any{}, []string{}
	for _, p := range list {
		var user dcUser
		_ = json.Unmarshal(p.User, &user)
		id := p.UserID
		if id == "" {
			id = user.ID
		}
		// The rest of a person comes along only when it is new.
		if known, ok := a.users[id]; ok && user.Username != "" {
			if deref(known.Avatar) != deref(user.Avatar) {
				pictures = append(pictures, id)
			}
			a.users[id] = user
		}
		if chat := chats[id]; chat != "" && p.Status != "" {
			people = append(people, map[string]any{"chat": chat, "state": p.Status, "lastSeen": 0})
			if contains(pictures, id) {
				pictures = append(pictures, chat)
			}
		}
	}
	a.mu.Unlock()
	if len(people) > 0 {
		a.emit("presence", map[string]any{"people": people})
	}
	for _, id := range pictures {
		a.emit("picture", map[string]any{"id": id})
	}
}

func deref(s *string) string {
	if s == nil {
		return ""
	}
	return *s
}

// presenceEvent handles what the gateway says about people right now.
func (a *dcAccount) presenceEvent(event string, raw json.RawMessage) {
	switch event {
	case "READY_SUPPLEMENTAL":
		var r struct {
			Merged struct {
				Friends []dcPresence `json:"friends"`
			} `json:"merged_presences"`
		}
		if json.Unmarshal(raw, &r) == nil {
			a.presences(r.Merged.Friends)
		}
	case "PRESENCE_UPDATE":
		var p dcPresence
		if json.Unmarshal(raw, &p) == nil {
			a.presences([]dcPresence{p})
		}
	case "TYPING_START":
		var d struct {
			ChannelID string    `json:"channel_id"`
			UserID    string    `json:"user_id"`
			Member    *dcMember `json:"member"`
		}
		if json.Unmarshal(raw, &d) != nil {
			return
		}
		a.mu.Lock()
		mine, name := d.UserID == a.me.ID, a.users[d.UserID].name()
		if m := d.Member; m != nil {
			if m.User != nil {
				a.remember(*m.User)
				name = m.User.name()
			}
			if deref(m.Nick) != "" {
				name = *m.Nick
			}
		}
		a.mu.Unlock()
		if !mine && validSnowflake(d.ChannelID) {
			a.emit("typing", map[string]any{"chat": d.ChannelID, "sender": d.UserID, "name": name, "on": true, "voice": false})
		}
	}
}
