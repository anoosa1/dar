package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"time"

	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

// Calls that ring: Discord's in direct messages, which Dar can take part in, and WhatsApp's,
// which it can only show and decline. "ring" events reach the pages and apps that are open.

// ringLasts is how long a call may ring; an offer that is older comes from while Dar was away.
const ringLasts = time.Minute

type ringOut struct {
	ID     string `json:"id"`
	Chat   string `json:"chat"`
	Sender string `json:"sender"`
	Name   string `json:"name"`
	// Place is the group's name, if it is a call in a group.
	Place string `json:"place,omitempty"`
	Video bool   `json:"video,omitempty"`
	On    bool   `json:"on"`
}

type declineParams struct {
	Account string `json:"account"`
	ID      string `json:"id"`
}

// ---- WhatsApp ----

type waRing struct {
	chat, sender, creator types.JID
	video                 bool
	at                    time.Time
}

// callEvent shows who calls. Someone who gave up, or was not heard, leaves a missed call.
func (a *account) callEvent(ctx context.Context, raw any) {
	switch evt := raw.(type) {
	case *events.CallOffer:
		_, video := evt.Data.GetOptionalChildByTag("video")
		a.rings(ctx, evt.BasicCallMeta, video)
	case *events.CallOfferNotice:
		a.rings(ctx, evt.BasicCallMeta, evt.Media == "video")
	case *events.CallAccept:
		if a.isMe(evt.From) {
			a.ringEnds(ctx, evt.CallID, false)
		}
	case *events.CallReject:
		if a.isMe(evt.From) {
			a.ringEnds(ctx, evt.CallID, false)
		}
	case *events.CallTerminate:
		a.ringEnds(ctx, evt.CallID, !strings.HasSuffix(evt.Reason, "_elsewhere"))
	}
}

func (a *account) rings(ctx context.Context, call types.BasicCallMeta, video bool) {
	sender := a.normalize(ctx, call.CallCreator, call.CallCreatorAlt)
	ring := waRing{chat: sender, sender: sender, creator: call.CallCreator, video: video, at: call.Timestamp}
	if !call.GroupJID.IsEmpty() {
		ring.chat = call.GroupJID
	}
	if call.CallID == "" || skipChat(sender) || skipChat(ring.chat) || a.isMe(call.CallCreator) {
		return
	}
	a.ringMu.Lock()
	if a.ringing == nil {
		a.ringing = map[string]waRing{}
	}
	for id, old := range a.ringing {
		if time.Since(old.at) > time.Hour {
			delete(a.ringing, id)
		}
	}
	a.ringing[call.CallID] = ring
	a.ringMu.Unlock()
	if time.Since(ring.at) < ringLasts {
		a.emit("ring", ring.out(call.CallID, a.personName(ctx, sender, ""), true))
	}
}

func (r waRing) out(id, name string, on bool) ringOut {
	return ringOut{ID: id, Chat: r.chat.String(), Sender: r.sender.String(), Name: name, Video: r.video, On: on}
}

func (a *account) ringEnds(ctx context.Context, id string, missed bool) {
	a.ringMu.Lock()
	ring, ok := a.ringing[id]
	delete(a.ringing, id)
	a.ringMu.Unlock()
	if !ok {
		return
	}
	name := a.personName(ctx, ring.sender, "")
	a.emit("ring", ring.out(id, name, false))
	if !missed {
		return
	}
	text := "Missed voice call"
	if ring.video {
		text = "Missed video call"
	}
	chat := chatInfo{ID: ring.chat.String(), Kind: kindOfChat(ring.chat)}
	if chat.Kind == "direct" {
		chat.Name = name
	}
	message := chatMessage{ID: "CALL-" + id, Chat: chat.ID, Sender: ring.sender.String(), SenderName: name, At: ring.at.UnixMilli(), Kind: "text", Text: text}
	a.ingest(ctx, map[string]any{"kind": "messages", "chats": []chatInfo{chat}, "messages": []chatMessage{message}})
}

func (b *bridge) callDecline(ctx context.Context, raw json.RawMessage) (any, error) {
	p, err := decode[declineParams](raw)
	if err != nil {
		return nil, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, err
	}
	a.ringMu.Lock()
	ring, ok := a.ringing[p.ID]
	a.ringMu.Unlock()
	if !ok {
		return nil, fail("notFound", "This call has ended.")
	}
	if err = a.client.RejectCall(ctx, ring.creator, p.ID); err != nil {
		return nil, fail("callFailed", "WhatsApp did not take the answer.")
	}
	a.ringEnds(ctx, p.ID, false)
	return map[string]any{}, nil
}

// ---- Discord ----

// dcDirectCall is a call in a direct message or a group of them.
type dcDirectCall struct {
	ringing []string
	voice   map[string]dcVoiceState
}

// directCall finds or begins the call of a chat; a.mu is held.
func (a *dcAccount) directCall(chat string) *dcDirectCall {
	c := a.calls[chat]
	if c == nil {
		c = &dcDirectCall{voice: map[string]dcVoiceState{}}
		a.calls[chat] = c
	}
	return c
}

func (a *dcAccount) callEvent(event string, raw json.RawMessage) {
	var d struct {
		ChannelID   string         `json:"channel_id"`
		Ringing     []string       `json:"ringing"`
		VoiceStates []dcVoiceState `json:"voice_states"`
	}
	if json.Unmarshal(raw, &d) != nil || d.ChannelID == "" {
		return
	}
	a.mu.Lock()
	mine := a.call
	if event == "CALL_DELETE" {
		delete(a.calls, d.ChannelID)
	} else {
		c := a.directCall(d.ChannelID)
		c.ringing = d.Ringing
		for _, vs := range d.VoiceStates {
			vs.ChannelID = &d.ChannelID
			c.voice[vs.UserID] = vs
		}
	}
	a.mu.Unlock()
	a.emitVoice(false, "")
	a.tellRing(d.ChannelID)
	if event == "CALL_CREATE" && mine != nil {
		mine.ringOthers(d.ChannelID)
	}
}

// directVoice follows who joins and leaves calls outside servers; a.mu is held.
func (a *dcAccount) directVoice(vs dcVoiceState) {
	chat := deref(vs.ChannelID)
	for id, c := range a.calls {
		if id != chat {
			delete(c.voice, vs.UserID)
		}
	}
	if chat != "" && a.privates[chat] != nil {
		a.directCall(chat).voice[vs.UserID] = vs
	}
}

// directOut lists who is in each call outside servers, and who is still being called; a.mu is held.
func (a *dcAccount) directOut() map[string][]dcVoiceMemberOut {
	out := map[string][]dcVoiceMemberOut{}
	for id, c := range a.calls {
		var list []dcVoiceMemberOut
		for user, vs := range c.voice {
			list = append(list, vs.out(a.nameOf(user)))
		}
		for _, user := range c.ringing {
			if _, in := c.voice[user]; !in && user != a.me.ID && len(c.voice) > 0 {
				list = append(list, dcVoiceMemberOut{ID: user, Name: a.nameOf(user), Ringing: true})
			}
		}
		if len(list) > 0 {
			sortMembers(list)
			out[id] = list
		}
	}
	return out
}

func (a *dcAccount) nameOf(user string) string {
	if u, ok := a.users[user]; ok {
		return u.name()
	}
	return "Someone"
}

// tellRing says when a chat begins or stops calling this account.
func (a *dcAccount) tellRing(chat string) {
	a.mu.Lock()
	c, private := a.calls[chat], a.privates[chat]
	on := c != nil && contains(c.ringing, a.me.ID)
	if on == a.rung[chat] {
		a.mu.Unlock()
		return
	}
	ring := ringOut{ID: chat, Chat: chat, On: on}
	if on {
		a.rung[chat] = true
		if private != nil {
			ring.Sender = private.other()
			if private.Type == channelGroupDM {
				ring.Place = a.privateChat(private).Name
			}
		}
		for user, vs := range c.voice {
			if user != a.me.ID {
				ring.Sender, ring.Video = user, vs.SelfVideo
			}
		}
		ring.Name = a.nameOf(ring.Sender)
	} else {
		delete(a.rung, chat)
	}
	a.mu.Unlock()
	a.emit("ring", ring)
}

// callsAnew forgets every call after a new session, which knows nothing of them yet.
func (a *dcAccount) callsAnew() {
	a.mu.Lock()
	a.calls = map[string]*dcDirectCall{}
	chats := make([]string, 0, len(a.rung))
	for chat := range a.rung {
		chats = append(chats, chat)
	}
	a.mu.Unlock()
	for _, chat := range chats {
		a.tellRing(chat)
	}
}

// ringOthers calls the people of a chat once the call that this account started exists.
func (c *dcCall) ringOthers(chat string) {
	c.mu.Lock()
	ring := c.ring && c.channelID == chat
	c.ring = c.ring && !ring
	c.mu.Unlock()
	if !ring {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(c.ctx, 30*time.Second)
		defer cancel()
		if err := c.a.api.do(ctx, http.MethodPost, "/channels/"+chat+"/call/ring", map[string]any{"recipients": nil}, nil); err != nil && ctx.Err() == nil {
			c.a.bridge.log.Warnf("Discord did not ring for %s: %v", c.a.id[:8], err)
		}
	}()
}

func (b *bridge) dcCallDecline(ctx context.Context, raw json.RawMessage) (any, error) {
	p, err := decode[declineParams](raw)
	if err != nil {
		return nil, err
	}
	a, err := b.discordRunning(p.Account)
	if err != nil {
		return nil, err
	}
	if !validSnowflake(p.ID) {
		return nil, fail("invalidInput", "Unknown call.")
	}
	return map[string]any{}, a.api.do(ctx, http.MethodPost, "/channels/"+p.ID+"/call/stop-ringing", map[string]any{}, nil)
}

// callText says in words how a call went, or nothing while it goes on.
func (a *dcAccount) callText(m *dcMessage) string {
	if m.Call == nil || deref(m.Call.Ended) == "" {
		return ""
	}
	began, err1 := time.Parse(time.RFC3339Nano, m.Timestamp)
	ended, err2 := time.Parse(time.RFC3339Nano, *m.Call.Ended)
	switch {
	case !contains(m.Call.People, a.me.ID) && m.Author.ID != a.me.ID:
		return "called. You missed it."
	case len(m.Call.People) < 2:
		return "called, but nobody answered."
	case err1 != nil || err2 != nil:
		return "started a call."
	}
	minutes := int(ended.Sub(began).Minutes())
	switch {
	case minutes < 1:
		return "started a call that lasted less than a minute."
	case minutes < 60:
		return fmt.Sprintf("started a call that lasted %d min.", minutes)
	}
	return fmt.Sprintf("started a call that lasted %d h %d min.", minutes/60, minutes%60)
}

// callMessage keeps the message of a call until it is over: only then is there something to
// say. It answers whether the message was about a call.
func (a *dcAccount) callMessage(ctx context.Context, m dcMessage) bool {
	a.mu.Lock()
	known, ok := a.callLog[m.ID]
	if m.Type != 3 && !ok {
		a.mu.Unlock()
		return false
	}
	if ok {
		if m.Call != nil {
			known.Call = m.Call
		}
		m = known
	}
	if m.Call == nil || deref(m.Call.Ended) == "" {
		if len(a.callLog) > 100 {
			a.callLog = map[string]dcMessage{}
		}
		a.callLog[m.ID] = m
		a.mu.Unlock()
		return true
	}
	delete(a.callLog, m.ID)
	// Whoever was there needs no notification.
	kind := "messages"
	if contains(m.Call.People, a.me.ID) {
		kind = "history"
	}
	a.mu.Unlock()
	if known, chats := a.knownChannel(&m); known {
		a.storeMessages(ctx, kind, []dcMessage{m}, chats)
	}
	return true
}
