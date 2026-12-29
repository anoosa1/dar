package main

import (
	"context"
	"encoding/json"
	"strings"
	"time"

	"go.mau.fi/whatsmeow/appstate"
	"go.mau.fi/whatsmeow/proto/waCommon"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
)

// targetParams names a message: its chat, ID and who sent it (the account's own JID for its messages).
type targetParams struct {
	Account string `json:"account"`
	Chat    string `json:"chat"`
	ID      string `json:"id"`
	Sender  string `json:"sender"`
	Text    string `json:"text"`
	Emoji   string `json:"emoji"`
	Kind    string `json:"kind"`
	FromMe  bool   `json:"fromMe"`
	Refs    []ref  `json:"refs"`
	// For marks: star or pin, whether to set it, and for how long a pin stays.
	Mark    string `json:"mark"`
	On      bool   `json:"on"`
	Seconds uint32 `json:"seconds"`
	// The answers chosen in a poll; none takes the vote back.
	Options []string `json:"options"`
}

func (b *bridge) target(raw json.RawMessage) (*account, targetParams, types.JID, types.JID, error) {
	a, p, chat, sender, err := b.chatTarget(raw)
	if err == nil && p.ID == "" {
		err = fail("invalidInput", "Unknown message.")
	}
	return a, p, chat, sender, err
}

// chatTarget is target for what concerns a whole chat.
func (b *bridge) chatTarget(raw json.RawMessage) (*account, targetParams, types.JID, types.JID, error) {
	p, err := decode[targetParams](raw)
	if err != nil {
		return nil, p, types.EmptyJID, types.EmptyJID, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, p, types.EmptyJID, types.EmptyJID, err
	}
	chat, err := types.ParseJID(p.Chat)
	if err != nil {
		return nil, p, types.EmptyJID, types.EmptyJID, fail("invalidInput", "Unknown message.")
	}
	sender := types.EmptyJID
	if p.Sender != "" {
		if sender, err = types.ParseJID(p.Sender); err != nil {
			return nil, p, types.EmptyJID, types.EmptyJID, fail("invalidInput", "Unknown sender.")
		}
	}
	return a, p, chat, sender, nil
}

func (a *account) sendNow(ctx context.Context, chat types.JID, msg *waE2E.Message) (map[string]any, error) {
	resp, err := a.client.SendMessage(ctx, chat, msg)
	if err != nil {
		return nil, fail("sendFailed", "WhatsApp did not accept the change.")
	}
	return map[string]any{"id": resp.ID, "at": resp.Timestamp.UnixMilli()}, nil
}

// react sets (or with an empty emoji, removes) the account's reaction to a message.
func (b *bridge) react(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, sender, err := b.target(raw)
	if err != nil {
		return nil, err
	}
	if len(p.Emoji) > 32 {
		return nil, fail("invalidInput", "Choose one emoji.")
	}
	return a.sendNow(ctx, chat, a.client.BuildReaction(chat, sender, p.ID, p.Emoji))
}

// edit replaces the text, or the caption, of one of the account's own messages.
func (b *bridge) edit(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, _, err := b.target(raw)
	if err != nil {
		return nil, err
	}
	caption := p.Kind != "" && p.Kind != "text"
	if strings.TrimSpace(p.Text) == "" && !caption || len(p.Text) > 65536 {
		return nil, fail("invalidInput", "Write the new text first.")
	}
	text, mentioned := a.numbered(ctx, chat, p.Text, p.Refs)
	var ci *waE2E.ContextInfo
	if len(mentioned) > 0 {
		ci = &waE2E.ContextInfo{MentionedJID: mentioned}
	}
	msg := &waE2E.Message{Conversation: proto.String(text)}
	if caption {
		stored, ok, err := getJSON[storedMedia](ctx, a.kv, mediaName(p.Chat, p.ID))
		if err != nil {
			return nil, err
		} else if !ok {
			return nil, fail("noMedia", "Dar doesn't have what WhatsApp needs to change this caption. Change it on your phone.")
		}
		if msg, err = stored.captioned(text, ci); err != nil {
			return nil, err
		}
	} else if ci != nil {
		msg = &waE2E.Message{ExtendedTextMessage: &waE2E.ExtendedTextMessage{Text: proto.String(text), ContextInfo: ci}}
	}
	return a.sendNow(ctx, chat, a.client.BuildEdit(chat, p.ID, msg))
}

// mark stars a message for the account, or pins it in its chat for everyone.
func (b *bridge) mark(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, sender, err := b.target(raw)
	if err != nil {
		return nil, err
	}
	if p.Mark == "star" {
		if p.FromMe {
			sender = chat // WhatsApp leaves the sender out where the chat already says it.
		}
		if err = a.client.SendAppState(ctx, appstate.BuildStar(chat, sender, p.ID, p.FromMe, p.On)); err != nil {
			return nil, fail("settingFailed", "WhatsApp did not accept the change.")
		}
		return map[string]any{}, nil
	}
	kind := waE2E.PinInChatMessage_UNPIN_FOR_ALL
	if p.On {
		kind = waE2E.PinInChatMessage_PIN_FOR_ALL
	}
	msg := &waE2E.Message{PinInChatMessage: &waE2E.PinInChatMessage{
		Key: a.client.BuildMessageKey(chat, sender, p.ID), Type: &kind, SenderTimestampMS: proto.Int64(time.Now().UnixMilli()),
	}}
	if p.On {
		msg.MessageContextInfo = &waE2E.MessageContextInfo{MessageAddOnDurationInSecs: proto.Uint32(p.Seconds)}
	}
	return a.sendNow(ctx, chat, msg)
}

// vote sends the account's whole choice in a poll.
func (b *bridge) vote(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, sender, err := b.target(raw)
	if err != nil {
		return nil, err
	}
	// The poll's key is stored under the form of the sender WhatsApp used for it.
	_, known, err := a.container.store.GetMessageSecret(ctx, chat, sender, p.ID)
	if err != nil {
		return nil, err
	} else if known.IsEmpty() {
		return nil, fail("noPoll", "Dar doesn't have this poll's key, so it can't vote in it. Vote on your phone.")
	}
	info := &types.MessageInfo{ID: p.ID, MessageSource: types.MessageSource{Chat: chat, Sender: known, IsFromMe: p.FromMe, IsGroup: chat.Server == types.GroupServer}}
	msg, err := a.client.BuildPollVote(ctx, info, p.Options)
	if err != nil {
		return nil, fail("sendFailed", "WhatsApp did not accept the vote.")
	}
	return a.sendNow(ctx, chat, msg)
}

// revoke deletes a message for everyone.
func (b *bridge) revoke(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, sender, err := b.target(raw)
	if err != nil {
		return nil, err
	}
	return a.sendNow(ctx, chat, a.client.BuildRevoke(chat, sender, p.ID))
}

type chatSettingParams struct {
	Account    string `json:"account"`
	Chat       string `json:"chat"`
	Pinned     *bool  `json:"pinned"`
	Archived   *bool  `json:"archived"`
	MutedUntil *int64 `json:"mutedUntil"` // Unix ms; -1 forever, 0 unmute
	LastAt     int64  `json:"lastAt"`
	LastID     string `json:"lastId"`
	LastSender string `json:"lastSender"`
	LastFromMe bool   `json:"lastFromMe"`
}

// chatSetting mutes, pins or archives a chat through WhatsApp's app state, so the phone follows.
func (b *bridge) chatSetting(ctx context.Context, raw json.RawMessage) (any, error) {
	p, err := decode[chatSettingParams](raw)
	if err != nil {
		return nil, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, err
	}
	chat, err := types.ParseJID(p.Chat)
	if err != nil {
		return nil, fail("invalidInput", "Unknown chat.")
	}
	var patch appstate.PatchInfo
	switch {
	case p.Pinned != nil:
		patch = appstate.BuildPin(chat, *p.Pinned)
	case p.MutedUntil != nil:
		if *p.MutedUntil == 0 {
			patch = appstate.BuildMute(chat, false, 0)
		} else if *p.MutedUntil < 0 {
			patch = appstate.BuildMute(chat, true, 0)
		} else {
			patch = appstate.BuildMuteAbs(chat, true, p.MutedUntil)
		}
	case p.Archived != nil:
		var key *waCommon.MessageKey
		if p.LastID != "" {
			sender := types.EmptyJID
			if p.LastSender != "" {
				sender, _ = types.ParseJID(p.LastSender)
			}
			if p.LastFromMe {
				sender = a.client.Store.GetJID()
			}
			key = a.client.BuildMessageKey(chat, sender, p.LastID)
		}
		patch = appstate.BuildArchive(chat, *p.Archived, time.UnixMilli(p.LastAt), key)
	default:
		return nil, fail("invalidInput", "Nothing to change.")
	}
	if err = a.client.SendAppState(ctx, patch); err != nil {
		return nil, fail("settingFailed", "WhatsApp did not accept the change.")
	}
	return map[string]any{}, nil
}

type person struct {
	JID   string `json:"jid"`
	Name  string `json:"name"`
	Admin bool   `json:"admin,omitempty"`
}

// mentionable lists whom a message in a chat can mention. The runtime filters by name.
func (b *bridge) mentionable(ctx context.Context, raw json.RawMessage) (any, error) {
	a, _, chat, _, err := b.chatTarget(raw)
	if err != nil {
		return nil, err
	}
	refs := []ref{}
	if chat.Server != types.GroupServer {
		return map[string]any{"items": refs}, nil
	}
	info, err := a.client.GetGroupInfo(ctx, chat)
	if err != nil {
		return nil, fail("infoFailed", "WhatsApp did not send the group's members.")
	}
	for _, member := range info.Participants {
		jid := a.normalize(ctx, member.JID, member.PhoneNumber)
		if !a.isMe(jid) {
			refs = append(refs, ref{Kind: "user", ID: jid.String(), Name: a.personName(ctx, jid, member.DisplayName)})
		}
	}
	return map[string]any{"items": refs}, nil
}

// groupInfo reads a group's subject, description and members.
func (b *bridge) groupInfo(ctx context.Context, raw json.RawMessage) (any, error) {
	p, err := decode[targetParams](raw)
	if err != nil {
		return nil, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, err
	}
	chat, err := types.ParseJID(p.Chat)
	if err != nil || chat.Server != types.GroupServer {
		return nil, fail("invalidInput", "Unknown group.")
	}
	info, err := a.client.GetGroupInfo(ctx, chat)
	if err != nil {
		return nil, fail("infoFailed", "WhatsApp did not send the group's details.")
	}
	members := make([]person, 0, len(info.Participants))
	for _, member := range info.Participants {
		jid := a.normalize(ctx, member.JID, member.PhoneNumber)
		name := a.personName(ctx, jid, member.DisplayName)
		members = append(members, person{JID: jid.String(), Name: name, Admin: member.IsAdmin || member.IsSuperAdmin})
	}
	mine := false
	for _, member := range info.Participants {
		mine = mine || (member.IsAdmin || member.IsSuperAdmin) && (a.isMe(member.JID) || a.isMe(member.PhoneNumber) || a.isMe(member.LID))
	}
	// Who may do what, so that nothing is offered that WhatsApp would refuse.
	return map[string]any{"name": info.Name, "topic": info.Topic, "members": members, "created": info.GroupCreated.UnixMilli(),
		"admin": mine, "announce": info.IsAnnounce, "locked": info.IsLocked, "disappearing": info.DisappearingTimer}, nil
}

type historyParams struct {
	Account string `json:"account"`
	Chat    string `json:"chat"`
	ID      string `json:"id"`
	FromMe  bool   `json:"fromMe"`
	At      int64  `json:"at"`
}

// requestHistory asks the phone for up to 50 messages before the oldest one Dar has; they arrive as history.
func (b *bridge) requestHistory(ctx context.Context, raw json.RawMessage) (any, error) {
	p, err := decode[historyParams](raw)
	if err != nil {
		return nil, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, err
	}
	chat, err := types.ParseJID(p.Chat)
	if err != nil || p.ID == "" {
		return nil, fail("invalidInput", "Unknown chat.")
	}
	info := &types.MessageInfo{MessageSource: types.MessageSource{Chat: chat, IsFromMe: p.FromMe}, ID: p.ID, Timestamp: time.UnixMilli(p.At)}
	if _, err = a.client.SendPeerMessage(ctx, a.client.BuildHistorySyncRequest(info, 50)); err != nil {
		return nil, fail("historyFailed", "Your phone could not be asked for earlier messages.")
	}
	return map[string]any{}, nil
}
