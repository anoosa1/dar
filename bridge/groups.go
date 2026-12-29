package main

import (
	"context"
	"encoding/json"
	"errors"
	"sort"
	"strings"
	"time"

	"go.mau.fi/whatsmeow"
	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/types"
	"go.mau.fi/whatsmeow/types/events"
)

// What people do with groups, contacts and chats besides writing: "manage" changes something on
// the platform, "look" only reads. Both name one action; the platforms have different ones.

type manageParams struct {
	Account string `json:"account"`
	Chat    string `json:"chat"`
	Server  string `json:"server"`
	Action  string `json:"action"`
	// Name of a group, thread or post, or whom to befriend.
	Name string `json:"name"`
	// Text is a description, the first message of a post, an invite link or what to search for.
	Text    string   `json:"text"`
	People  []string `json:"people"`
	User    string   `json:"user"`
	Message string   `json:"message"`
	On      bool     `json:"on"`
	Seconds int64    `json:"seconds"`
	Notify  string   `json:"notify"`
	Offset  int      `json:"offset"`
}

const (
	groupNameLimit  = 100
	groupTopicLimit = 2048
	inviteAddress   = "https://chat.whatsapp.com/"
	statusLasts     = 24 * time.Hour
)

// timers are the disappearing times WhatsApp has, in seconds.
var timers = map[int64]time.Duration{0: 0, 86400: whatsmeow.DisappearingTimer24Hours, 604800: whatsmeow.DisappearingTimer7Days, 7776000: whatsmeow.DisappearingTimer90Days}

func (b *bridge) managed(raw json.RawMessage) (*account, manageParams, types.JID, error) {
	p, err := decode[manageParams](raw)
	if err != nil {
		return nil, p, types.EmptyJID, err
	}
	a, err := b.running(p.Account)
	if err != nil {
		return nil, p, types.EmptyJID, err
	}
	if p.Chat == "" {
		return a, p, types.EmptyJID, nil
	}
	chat, err := types.ParseJID(p.Chat)
	if err != nil {
		return nil, p, types.EmptyJID, fail("invalidInput", "Unknown chat.")
	}
	return a, p, chat, nil
}

func personJIDs(ids []string) ([]types.JID, error) {
	if len(ids) == 0 || len(ids) > 256 {
		return nil, fail("invalidInput", "Choose people first.")
	}
	out := make([]types.JID, 0, len(ids))
	for _, id := range ids {
		jid, err := types.ParseJID(id)
		if err != nil || jid.User == "" || jid.Server != types.DefaultUserServer && jid.Server != types.HiddenUserServer {
			return nil, fail("invalidInput", "Unknown person.")
		}
		out = append(out, jid)
	}
	return out, nil
}

// inviteCode is the code in an invite link, or the code itself.
func inviteCode(text string) (string, error) {
	code := strings.TrimSpace(text)
	if _, after, ok := strings.Cut(code, "chat.whatsapp.com/"); ok {
		code = strings.TrimPrefix(after, "invite/")
	}
	code, _, _ = strings.Cut(code, "?")
	if len(code) < 10 || len(code) > 64 || strings.Trim(code, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-") != "" {
		return "", fail("invalidInput", "This is not an invite link of WhatsApp.")
	}
	return code, nil
}

func groupError(err error) error {
	switch {
	case err == nil:
		return nil
	case errors.Is(err, whatsmeow.ErrIQForbidden), errors.Is(err, whatsmeow.ErrIQNotAuthorized), errors.Is(err, whatsmeow.ErrNotInGroup):
		return fail("forbidden", "Only the group's admins can do this.")
	case errors.Is(err, whatsmeow.ErrIQNotAcceptable):
		return fail("invalidInput", "WhatsApp did not accept this.")
	case errors.Is(err, whatsmeow.ErrInviteLinkInvalid), errors.Is(err, whatsmeow.ErrInviteLinkRevoked):
		return fail("notFound", "This invite link does not work any more.")
	case errors.Is(err, whatsmeow.ErrIQNotFound), errors.Is(err, whatsmeow.ErrGroupNotFound):
		return fail("notFound", "WhatsApp does not have this group any more.")
	}
	return fail("settingFailed", "WhatsApp did not accept the change.")
}

// storeGroup makes a group known to Dar, also one without messages.
func (a *account) storeGroup(ctx context.Context, jid types.JID, name string) error {
	chat := chatInfo{ID: jid.String(), Kind: "group", Name: name, At: time.Now().UnixMilli()}
	if !a.ingest(ctx, map[string]any{"kind": "messages", "chats": []chatInfo{chat}, "messages": []chatMessage{}}) {
		return fail("storeFailed", "The group could not be stored.")
	}
	return nil
}

var groupChanges = map[string]whatsmeow.ParticipantChange{
	"add": whatsmeow.ParticipantChangeAdd, "remove": whatsmeow.ParticipantChangeRemove,
	"promote": whatsmeow.ParticipantChangePromote, "demote": whatsmeow.ParticipantChangeDemote,
}

func (b *bridge) manage(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, err := b.managed(raw)
	if err != nil {
		return nil, err
	}
	done := map[string]any{}
	isGroup := chat.Server == types.GroupServer
	name := strings.TrimSpace(p.Name)
	switch p.Action {
	case "createGroup":
		people, err := personJIDs(p.People)
		if err != nil {
			return nil, err
		}
		if name == "" || len([]rune(name)) > groupNameLimit {
			return nil, fail("invalidInput", "A group needs a name of up to 100 letters.")
		}
		info, err := a.client.CreateGroup(ctx, whatsmeow.ReqCreateGroup{Name: name, Participants: people})
		if err != nil {
			return nil, groupError(err)
		}
		done["left"] = a.refused(ctx, info.Participants)
		done["chat"] = info.JID.String()
		return done, a.storeGroup(ctx, info.JID, name)
	case "joinGroup":
		code, err := inviteCode(p.Text)
		if err != nil {
			return nil, err
		}
		info, err := a.client.GetGroupInfoFromLink(ctx, code)
		if err != nil {
			return nil, groupError(err)
		}
		jid, err := a.client.JoinGroupWithLink(ctx, code)
		if err != nil {
			return nil, groupError(err)
		}
		if jid.IsEmpty() || info.IsJoinApprovalRequired {
			// The admins have to let the account in first.
			done["asked"] = true
			return done, nil
		}
		done["chat"] = jid.String()
		return done, a.storeGroup(ctx, jid, info.Name)
	case "openStatus":
		// The chat with everyone's status updates, also before the first one came.
		status := chatInfo{ID: types.StatusBroadcastJID.String(), Kind: "status"}
		if !a.ingest(ctx, map[string]any{"kind": "messages", "chats": []chatInfo{status}, "messages": []chatMessage{}}) {
			return nil, fail("storeFailed", "Status updates could not be opened.")
		}
		done["chat"] = status.ID
		return done, nil
	case "block", "unblock":
		people, err := personJIDs([]string{p.User})
		if err != nil {
			return nil, err
		}
		action := events.BlocklistChangeActionBlock
		if p.Action == "unblock" {
			action = events.BlocklistChangeActionUnblock
		}
		if _, err = a.client.UpdateBlocklist(ctx, people[0], action, ""); err != nil {
			return nil, fail("settingFailed", "WhatsApp did not accept the change.")
		}
		return done, nil
	case "disappearing":
		timer, ok := timers[p.Seconds]
		if !ok || !isGroup && chat.Server != types.DefaultUserServer && chat.Server != types.HiddenUserServer {
			return nil, fail("invalidInput", "Messages can disappear after a day, a week or 90 days.")
		}
		if err = a.client.SetDisappearingTimer(ctx, chat, timer, time.Now()); err != nil {
			return nil, groupError(err)
		}
		return done, a.setTimer(ctx, chat, p.Seconds)
	}
	if !isGroup {
		return nil, fail("invalidInput", "Unknown group.")
	}
	if change, ok := groupChanges[p.Action]; ok {
		people, err := personJIDs(p.People)
		if err != nil {
			return nil, err
		}
		changed, err := a.client.UpdateGroupParticipants(ctx, chat, people, change)
		if err != nil {
			return nil, groupError(err)
		}
		done["left"] = a.refused(ctx, changed)
		return done, nil
	}
	switch p.Action {
	case "rename":
		if name == "" || len([]rune(name)) > groupNameLimit {
			return nil, fail("invalidInput", "A group needs a name of up to 100 letters.")
		}
		if err = a.client.SetGroupName(ctx, chat, name); err == nil {
			a.chatState(ctx, chat, chatInfo{Name: name})
		}
	case "describe":
		if len([]rune(p.Text)) > groupTopicLimit {
			return nil, fail("invalidInput", "The description is too long.")
		}
		err = a.client.SetGroupTopic(ctx, chat, "", "", strings.TrimSpace(p.Text))
	case "announce":
		err = a.client.SetGroupAnnounce(ctx, chat, p.On)
	case "locked":
		err = a.client.SetGroupLocked(ctx, chat, p.On)
	case "leaveGroup":
		err = a.client.LeaveGroup(ctx, chat)
	case "resetInvite":
		done["link"], err = a.client.GetGroupInviteLink(ctx, chat, true)
	default:
		return nil, fail("unsupported", "WhatsApp has nothing like this.")
	}
	return done, groupError(err)
}

// refused names the people WhatsApp did not add, mostly because of their privacy settings.
func (a *account) refused(ctx context.Context, members []types.GroupParticipant) []string {
	names := []string{}
	for _, m := range members {
		if m.Error != 0 {
			names = append(names, a.personName(ctx, a.normalize(ctx, m.JID, m.PhoneNumber), m.DisplayName))
		}
	}
	return names
}

func (b *bridge) look(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, chat, err := b.managed(raw)
	if err != nil {
		return nil, err
	}
	switch p.Action {
	case "invite":
		if chat.Server != types.GroupServer {
			return nil, fail("invalidInput", "Unknown group.")
		}
		link, err := a.client.GetGroupInviteLink(ctx, chat, false)
		return map[string]any{"link": link}, groupError(err)
	case "inviteInfo":
		code, err := inviteCode(p.Text)
		if err != nil {
			return nil, err
		}
		info, err := a.client.GetGroupInfoFromLink(ctx, code)
		if err != nil {
			return nil, groupError(err)
		}
		count := max(info.ParticipantCount, len(info.Participants))
		return map[string]any{"name": info.Name, "topic": info.Topic, "members": count}, nil
	case "blocked":
		list, err := a.client.GetBlocklist(ctx, "")
		if err != nil {
			return nil, fail("infoFailed", "WhatsApp did not send who is blocked.")
		}
		people := []person{}
		for _, item := range list.Items {
			jid := item.PN
			if jid.IsEmpty() {
				jid = a.normalize(ctx, item.LID, types.EmptyJID)
			}
			people = append(people, person{JID: jid.String(), Name: a.personName(ctx, jid, "")})
		}
		sort.Slice(people, func(i, j int) bool { return strings.ToLower(people[i].Name) < strings.ToLower(people[j].Name) })
		return map[string]any{"items": people}, nil
	case "disappearing":
		return map[string]any{"seconds": a.timer(ctx, chat)}, nil
	}
	return nil, fail("unsupported", "WhatsApp has nothing like this.")
}

// ---- Disappearing messages ----

func timerName(chat types.JID) string { return "timer/" + chat.String() }

// timer is how long messages last in a chat, in seconds; 0 for as long as they stay.
func (a *account) timer(ctx context.Context, chat types.JID) int64 {
	seconds, _, _ := getJSON[int64](ctx, a.kv, timerName(a.normalize(ctx, chat, types.EmptyJID)))
	return seconds
}

func (a *account) setTimer(ctx context.Context, chat types.JID, seconds int64) error {
	chat = a.normalize(ctx, chat, types.EmptyJID)
	if a.kv == nil || a.timer(ctx, chat) == seconds {
		return nil
	}
	return putJSON(ctx, a.kv, timerName(chat), seconds, 0)
}

// expiry is when a message disappears, in Unix ms, and 0 when it stays. A chat's timer is
// learned from the messages in it, as WhatsApp's apps do.
func (a *account) expiry(ctx context.Context, chat types.JID, at int64, msg *waE2E.Message) int64 {
	if chat == types.StatusBroadcastJID {
		return at + statusLasts.Milliseconds()
	}
	seconds := int64(contextOf(msg).GetExpiration())
	if seconds == 0 {
		return 0
	}
	if time.Since(time.UnixMilli(at)) < time.Hour {
		_ = a.setTimer(ctx, chat, seconds)
	}
	return at + seconds*1000
}
