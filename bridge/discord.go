package main

import (
	"context"
	"encoding/json"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// A Discord account: a user session (not a bot) linked by QR sign-in. The bridge keeps the
// servers, channels, roles and friends it needs in memory and hands chats and messages to
// the runtime like WhatsApp's.

type discordURLs struct{ api, gateway, remoteAuth, voiceScheme string }

var defaultDiscordURLs = discordURLs{api: discordAPIBase, gateway: discordGatewayURL, remoteAuth: remoteAuthURL, voiceScheme: "wss"}

const (
	keyDiscordToken = "discord/token"
	keyDiscordUser  = "discord/user"
	permAdmin       = 1 << 3
	permView        = 1 << 10
	permMentionAll  = 1 << 17
)

type guildState struct {
	id, name, ownerID string
	icon              *string
	order             int
	roles             map[string]dcRole
	myRoles           []string
	channels          map[string]*dcChannel
	mutedUntil        int64
	voice             map[string]dcVoiceState // by user
	nicks             map[string]string
	seen              map[string]string // who wrote lately, by user
	emojis            []dcEmoji
	stickers          []dcSticker
	notify            int // 0 every message, 1 mentions, 2 nothing
	quietEveryone     bool
}

type readState struct {
	last     string
	mentions int
}

type dcAccount struct {
	id      string
	bridge  *bridge
	kv      *kv
	api     *discordAPI
	cancel  context.CancelFunc
	linking atomic.Bool
	stopped atomic.Bool

	watching watching

	mu          sync.Mutex
	me          dcUser
	status      string // the person's own choice: online, idle, dnd or invisible
	users       map[string]dcUser
	guilds      map[string]*guildState
	privates    map[string]*dcChannel
	friends     map[string]bool
	relations   map[string]int                  // friends, blocked and requests, as Discord numbers them
	lists       map[string]chan json.RawMessage // member lists under way, by server
	reads       map[string]readState
	channelMute map[string]int64
	asked       map[string]chan []dcMember // member searches under way, by nonce
	call        *dcCall
	calls       map[string]*dcDirectCall // under way in direct messages, by chat
	rung        map[string]bool          // the ones that ring here
	callLog     map[string]dcMessage     // messages of calls that go on
	gw          atomic.Pointer[gateway]
}

func (b *bridge) newDiscordAccount(id string) *dcAccount {
	return &dcAccount{id: id, bridge: b, kv: newKV(id, b.backend), users: map[string]dcUser{}, guilds: map[string]*guildState{},
		privates: map[string]*dcChannel{}, friends: map[string]bool{}, relations: map[string]int{}, lists: map[string]chan json.RawMessage{}, reads: map[string]readState{}, channelMute: map[string]int64{}, asked: map[string]chan []dcMember{},
		calls: map[string]*dcDirectCall{}, rung: map[string]bool{}, callLog: map[string]dcMessage{}}
}

func (a *dcAccount) emit(event string, data any) { a.bridge.peer.emit(a.id, event, data) }

func (a *dcAccount) ingest(ctx context.Context, data map[string]any) bool {
	data["account"] = a.id
	ctx, cancel := context.WithTimeout(ctx, 2*time.Minute)
	defer cancel()
	if err := a.bridge.peer.call(ctx, "ingest", data, nil); err != nil {
		a.bridge.log.Warnf("Storing Discord %s for %s failed: %v", data["kind"], a.id[:8], err)
		return false
	}
	return true
}

func (a *dcAccount) stop() {
	a.mu.Lock()
	call := a.call
	a.mu.Unlock()
	if call != nil {
		call.end("stopped", true)
	}
	a.stopped.Store(true)
	if a.cancel != nil {
		a.cancel()
	}
}

// start opens the gateway with a stored token.
func (a *dcAccount) start(token string) {
	ctx, cancel := context.WithCancel(context.Background())
	a.cancel = cancel
	a.api = newDiscordAPI(a.bridge.discordURLs.api, token)
	g := &gateway{url: a.bridge.discordURLs.gateway, token: token, dispatch: a.dispatch, presence: a.presence, state: func(state, detail string) {
		switch state {
		case "connected":
			a.emit("connected", map[string]any{})
		case "disconnected":
			a.emit("disconnected", map[string]any{"reason": detail})
		case "loggedOut":
			a.emit("loggedOut", map[string]any{"reason": detail})
			go a.bridge.stop(a.id)
		case "failed":
			a.emit("outdated", map[string]any{})
			go a.bridge.stop(a.id)
		}
	}}
	a.gw.Store(g)
	go g.run(ctx)
}

// ---- READY and state ----

func muteUntil(muted bool, config *struct {
	EndTime *string `json:"end_time"`
}) int64 {
	if !muted {
		return 0
	}
	if config == nil || config.EndTime == nil || *config.EndTime == "" {
		return -1
	}
	end, err := time.Parse(time.RFC3339Nano, *config.EndTime)
	if err != nil {
		return -1
	}
	if end.Before(time.Now()) {
		return 0
	}
	return end.UnixMilli()
}

type guildSettings struct {
	GuildID    *string `json:"guild_id"`
	Muted      bool    `json:"muted"`
	MuteConfig *struct {
		EndTime *string `json:"end_time"`
	} `json:"mute_config"`
	Notify           int  `json:"message_notifications"`
	QuietEveryone    bool `json:"suppress_everyone"`
	ChannelOverrides []struct {
		ChannelID  string `json:"channel_id"`
		Muted      bool   `json:"muted"`
		MuteConfig *struct {
			EndTime *string `json:"end_time"`
		} `json:"mute_config"`
	} `json:"channel_overrides"`
}

// entries reads a list Discord sends either plainly or as {"entries": [...]}.
func entries[T any](raw json.RawMessage) []T {
	var list []T
	if json.Unmarshal(raw, &list) == nil {
		return list
	}
	var versioned struct {
		Entries []T `json:"entries"`
	}
	_ = json.Unmarshal(raw, &versioned)
	return versioned.Entries
}

func (a *dcAccount) applySettings(list []guildSettings) {
	for _, s := range list {
		muted := muteUntil(s.Muted, s.MuteConfig)
		if s.GuildID != nil && *s.GuildID != "" {
			if g := a.guilds[*s.GuildID]; g != nil {
				g.mutedUntil, g.notify, g.quietEveryone = muted, s.Notify, s.QuietEveryone
			}
		}
		for _, o := range s.ChannelOverrides {
			a.channelMute[o.ChannelID] = muteUntil(o.Muted, o.MuteConfig)
		}
	}
}

func newGuildState(g dcGuild, order int) *guildState {
	s := &guildState{id: g.ID, name: g.Name, ownerID: g.OwnerID, icon: g.Icon, order: order, roles: map[string]dcRole{}, channels: map[string]*dcChannel{},
		voice: map[string]dcVoiceState{}, nicks: map[string]string{}, seen: map[string]string{}, emojis: g.Emojis, stickers: g.Stickers}
	if g.Properties != nil {
		if g.Properties.Name != "" {
			s.name = g.Properties.Name
		}
		if g.Properties.OwnerID != "" {
			s.ownerID = g.Properties.OwnerID
		}
		if g.Properties.Icon != nil {
			s.icon = g.Properties.Icon
		}
	}
	for _, r := range g.Roles {
		s.roles[r.ID] = r
	}
	for i := range g.Channels {
		c := g.Channels[i]
		c.GuildID = g.ID
		s.channels[c.ID] = &c
	}
	for i := range g.Threads {
		c := g.Threads[i]
		c.GuildID = g.ID
		s.channels[c.ID] = &c
	}
	return s
}

func (a *dcAccount) ready(ctx context.Context, raw json.RawMessage) {
	var r struct {
		User              dcUser            `json:"user"`
		Users             []dcUser          `json:"users"`
		Guilds            []dcGuild         `json:"guilds"`
		MergedMembers     [][]dcMember      `json:"merged_members"`
		PrivateChannels   []dcChannel       `json:"private_channels"`
		ReadState         json.RawMessage   `json:"read_state"`
		UserGuildSettings json.RawMessage   `json:"user_guild_settings"`
		Relationships     []json.RawMessage `json:"relationships"`
		Presences         []dcPresence      `json:"presences"`
		Settings          struct {
			Status string `json:"status"`
		} `json:"user_settings"`
	}
	if err := json.Unmarshal(raw, &r); err != nil {
		a.bridge.log.Warnf("Discord READY could not be read: %v", err)
		return
	}
	kept, _, _ := getJSON[[]dcChannel](ctx, a.kv, keyDiscordThreads)
	a.mu.Lock()
	a.me, a.status = r.User, r.Settings.Status
	a.users = map[string]dcUser{r.User.ID: r.User}
	for _, u := range r.Users {
		a.users[u.ID] = u
	}
	a.guilds = map[string]*guildState{}
	for i, g := range r.Guilds {
		if g.Unavailable {
			continue
		}
		s := newGuildState(g, i)
		members := g.Members
		if i < len(r.MergedMembers) {
			members = append(members, r.MergedMembers[i]...)
		}
		for _, m := range members {
			if m.id() == r.User.ID {
				s.myRoles = m.Roles
			}
		}
		for _, vs := range g.VoiceStates {
			vs.GuildID = g.ID
			a.setVoiceState(s, vs)
		}
		a.guilds[g.ID] = s
	}
	a.restoreThreads(kept)
	a.privates = map[string]*dcChannel{}
	for i := range r.PrivateChannels {
		c := r.PrivateChannels[i]
		a.privates[c.ID] = &c
	}
	a.reads = map[string]readState{}
	for _, s := range entries[struct {
		ID            string `json:"id"`
		LastMessageID flexID `json:"last_message_id"`
		MentionCount  int    `json:"mention_count"`
		ReadStateType int    `json:"read_state_type"`
	}](r.ReadState) {
		if s.ReadStateType == 0 {
			a.reads[s.ID] = readState{last: string(s.LastMessageID), mentions: s.MentionCount}
		}
	}
	a.channelMute = map[string]int64{}
	a.applySettings(entries[guildSettings](r.UserGuildSettings))
	a.friends, a.relations = map[string]bool{}, map[string]int{}
	for _, raw := range r.Relationships {
		a.addRelationship(raw)
	}
	a.mu.Unlock()
	a.storeUser(ctx)

	// Servers first (removing ones Dar no longer sees), then each server's channels, then DMs.
	a.ingest(ctx, map[string]any{"kind": "servers", "servers": a.serversOut(), "complete": true})
	a.mu.Lock()
	ids := make([]string, 0, len(a.guilds))
	for id := range a.guilds {
		ids = append(ids, id)
	}
	a.mu.Unlock()
	for _, id := range ids {
		a.syncGuild(ctx, id)
	}
	a.syncPrivates(ctx, nil)
	a.callsAnew()
	a.emitVoice(true)
	a.emit("connected", map[string]any{"name": r.User.name()})
	a.presences(r.Presences)
	a.resumePresence(ctx)
	// A new gateway session drops any voice connection of the old one.
	a.mu.Lock()
	call := a.call
	a.mu.Unlock()
	if call != nil {
		go call.rejoin()
	}
}

func (a *dcAccount) storeUser(ctx context.Context) {
	a.mu.Lock()
	me := a.me
	a.mu.Unlock()
	if me.ID != "" {
		_ = putJSON(ctx, a.kv, keyDiscordUser, me, 0)
	}
}

func (a *dcAccount) addRelationship(raw json.RawMessage) {
	var rel struct {
		ID     string  `json:"id"`
		Type   int     `json:"type"`
		UserID string  `json:"user_id"`
		User   *dcUser `json:"user"`
	}
	if json.Unmarshal(raw, &rel) != nil {
		return
	}
	id := rel.UserID
	if id == "" {
		id = rel.ID
	}
	if rel.User != nil {
		a.users[rel.User.ID] = *rel.User
		id = rel.User.ID
	}
	a.relations[id] = rel.Type
	if rel.Type == 1 {
		a.friends[id] = true
	} else {
		delete(a.friends, id)
	}
}

// serversOut lists the servers in the order READY gave them. Call without a.mu held.
func (a *dcAccount) serversOut() []dcServerOut {
	a.mu.Lock()
	defer a.mu.Unlock()
	out := make([]dcServerOut, 0, len(a.guilds))
	for _, g := range a.guilds {
		out = append(out, dcServerOut{ID: g.id, Name: g.name, Order: fmt.Sprintf("%05d", g.order), MutedUntil: g.mutedUntil})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Order < out[j].Order })
	return out
}

// permissions computes what the account may do in a guild channel.
func (g *guildState) permissions(c *dcChannel, me string) int64 {
	if g.ownerID == me {
		return -1
	}
	base := int64(g.roles[g.id].Permissions)
	for _, id := range g.myRoles {
		base |= int64(g.roles[id].Permissions)
	}
	if base&permAdmin != 0 {
		return -1
	}
	var allow, deny int64
	for _, o := range c.Overwrites {
		if o.Type == 0 && o.ID == g.id {
			base = base&^int64(o.Deny) | int64(o.Allow)
		}
	}
	for _, o := range c.Overwrites {
		if o.Type == 0 && o.ID != g.id && contains(g.myRoles, o.ID) {
			allow |= int64(o.Allow)
			deny |= int64(o.Deny)
		}
	}
	base = base&^deny | allow
	for _, o := range c.Overwrites {
		if o.Type == 1 && o.ID == me {
			base = base&^int64(o.Deny) | int64(o.Allow)
		}
	}
	return base
}

func contains(list []string, value string) bool {
	for _, v := range list {
		if v == value {
			return true
		}
	}
	return false
}

func (a *dcAccount) unreadOf(c *dcChannel) (int, int) {
	last := string(c.LastMessageID)
	read, known := a.reads[c.ID]
	unread := 0
	if last != "" && (!known || snowflakeLess(read.last, last)) {
		unread = 1
	}
	if read.mentions > unread {
		unread = read.mentions
	}
	return unread, read.mentions
}

// guildChats lists a guild's text and voice channels the account can see, in Discord's order:
// channels without a category first, then each category; text before voice within one.
func (a *dcAccount) guildChats(g *guildState) []dcChatOut {
	out := []dcChatOut{}
	for _, c := range g.channels {
		if c.Type != channelText && c.Type != channelNews && c.Type != channelVoice && !c.isForum() && !c.isThread() {
			continue
		}
		if !g.mayView(c, a.me.ID) {
			continue
		}
		home := g.home(c)
		if c.isThread() && home == c {
			continue // Its channel is not there any more.
		}
		section, sectionPos := "", -1
		if home.ParentID != nil {
			if parent := g.channels[*home.ParentID]; parent != nil {
				section, sectionPos = parent.Name, parent.Position
			}
		}
		kind, voice := "channel", 0
		if c.Type == channelVoice {
			kind, voice = "voice", 1
		}
		unread, mentions := a.unreadOf(c)
		muted := a.channelMute[c.ID]
		topic := ""
		if c.Topic != nil {
			topic = *c.Topic
		}
		order := fmt.Sprintf("%06d/%d/%06d/%s", sectionPos+1, voice, home.Position, home.ID)
		switch {
		case c.isForum():
			kind = "forum"
		case c.isThread():
			// A thread stands below its channel, and says which one that is.
			kind, topic = "thread", "#"+home.Name
			order += "/" + c.ID
		}
		out = append(out, dcChatOut{ID: c.ID, Kind: kind, Name: c.Name, ServerID: g.id, Section: section, Topic: topic,
			Order: order, Unread: &unread, Mentions: &mentions, MutedUntil: &muted, At: snowflakeTime(string(c.LastMessageID))})
	}
	return out
}

// syncGuild stores a guild's visible channels and removes ones it no longer has.
func (a *dcAccount) syncGuild(ctx context.Context, id string) {
	a.mu.Lock()
	g := a.guilds[id]
	var chats []dcChatOut
	if g != nil {
		chats = a.guildChats(g)
	}
	a.mu.Unlock()
	if g == nil {
		return
	}
	a.ingest(ctx, map[string]any{"kind": "channels", "serverId": id, "chats": chats, "complete": true})
}

func (a *dcAccount) privateChat(c *dcChannel) dcChatOut {
	kind, name := "direct", c.Name
	var people []string
	for _, id := range c.RecipientIDs {
		if u, ok := a.users[id]; ok {
			people = append(people, u.name())
		}
	}
	for _, u := range c.Recipients {
		a.users[u.ID] = u
		people = append(people, u.name())
	}
	if c.Type == channelGroupDM {
		kind = "group"
	}
	if name == "" {
		name = strings.Join(people, ", ")
	}
	unread, mentions := a.unreadOf(c)
	if mentions > unread {
		unread = mentions
	}
	muted := a.channelMute[c.ID]
	return dcChatOut{ID: c.ID, Kind: kind, Name: name, Unread: &unread, Mentions: &mentions, MutedUntil: &muted, At: snowflakeTime(string(c.LastMessageID))}
}

// syncPrivates stores direct messages and group DMs (all of them when ids is nil).
func (a *dcAccount) syncPrivates(ctx context.Context, ids []string) {
	a.mu.Lock()
	var chats []dcChatOut
	for id, c := range a.privates {
		if ids != nil && !contains(ids, id) {
			continue
		}
		if c.Type == channelDM || c.Type == channelGroupDM {
			chats = append(chats, a.privateChat(c))
		}
	}
	a.mu.Unlock()
	for start := 0; start < len(chats); start += 1000 {
		a.ingest(ctx, map[string]any{"kind": "chats", "chats": chats[start:min(start+1000, len(chats))]})
	}
}

// ---- Messages ----

func (a *dcAccount) channelName(id string) string {
	for _, g := range a.guilds {
		if c := g.channels[id]; c != nil {
			return c.Name
		}
	}
	return ""
}

func (a *dcAccount) roleName(guild, id string) string {
	if g := a.guilds[guild]; g != nil {
		return g.roles[id].Name
	}
	return ""
}

// render turns Discord's markup for mentions, channels, roles and custom emoji into plain text,
// and says what it stood for.
func (a *dcAccount) render(m *dcMessage) (string, []ref) {
	var refs []ref
	text := m.Content
	if m.MentionEveryone {
		for _, name := range []string{"everyone", "here"} {
			if strings.Contains(text, "@"+name) {
				refs = append(refs, ref{Kind: "everyone", ID: name, Name: name})
			}
		}
	}
	if !strings.Contains(text, "<") {
		return text, refs
	}
	mentioned := map[string]string{}
	for _, u := range m.Mentions {
		mentioned[u.ID] = u.name()
	}
	var out strings.Builder
	for {
		start := strings.IndexByte(text, '<')
		if start < 0 {
			out.WriteString(text)
			break
		}
		end := strings.IndexByte(text[start:], '>')
		if end < 0 {
			out.WriteString(text)
			break
		}
		out.WriteString(text[:start])
		token, r := text[start+1:start+end], ref{}
		switch {
		case strings.HasPrefix(token, "@&"):
			r = ref{Kind: "role", ID: token[2:], Name: a.roleName(m.GuildID, token[2:])}
		case strings.HasPrefix(token, "@"):
			id := strings.TrimPrefix(token[1:], "!")
			r = ref{Kind: "user", ID: id}
			if name, ok := mentioned[id]; ok {
				r.Name = name
			} else if u, ok := a.users[id]; ok {
				r.Name = u.name()
			}
		case strings.HasPrefix(token, "#"):
			r = ref{Kind: "channel", ID: token[1:], Name: a.channelName(token[1:])}
		case strings.HasPrefix(token, ":") || strings.HasPrefix(token, "a:"):
			if parts := strings.Split(token, ":"); len(parts) == 3 {
				r = ref{Kind: "emoji", ID: parts[2], Name: parts[1], Animated: parts[0] == "a"}
			}
		}
		if r.Name != "" && validSnowflake(r.ID) {
			out.WriteString(r.token())
			refs = addRef(refs, r)
		} else {
			out.WriteString("<" + token + ">")
		}
		text = text[start+end+1:]
	}
	return out.String(), refs
}

func (a *dcAccount) senderName(m *dcMessage) string {
	if m.Member != nil && m.Member.Nick != nil && *m.Member.Nick != "" {
		return *m.Member.Nick
	}
	return m.Author.name()
}

func attachmentKind(at dcAttachment, flags int) (string, string) {
	mime := strings.ToLower(strings.TrimSpace(strings.SplitN(at.ContentType, ";", 2)[0]))
	if mime == "" {
		mime = mimeByName(at.Filename)
	}
	switch {
	case flags&(1<<13) != 0:
		return "voice", mime
	case strings.HasPrefix(mime, "image/"):
		return "image", mime
	case strings.HasPrefix(mime, "video/"):
		return "video", mime
	case strings.HasPrefix(mime, "audio/"):
		return "audio", mime
	}
	return "document", mime
}

// mediaURL is where an attachment can be fetched; kept encrypted in the key store.
type dcStoredMedia struct {
	URL string `json:"url"`
}

// fileOut is one attachment as Dar stores it.
func fileOut(at dcAttachment, flags int) dcFileOut {
	kind, mime := attachmentKind(at, flags)
	return dcFileOut{Kind: kind, FileName: at.Filename, Media: &mediaInfo{Mime: mime, Size: at.Size, Width: at.Width, Height: at.Height, Seconds: uint32(at.Duration + 0.5)}}
}

// convertMessage maps a Discord message to what Dar stores, with the URLs of its files to remember.
func (a *dcAccount) convertMessage(m *dcMessage) (dcMessageOut, []string, bool) {
	var out dcMessageOut
	var d details
	whole, forwarded := m.forwarded()
	if m = &whole; forwarded {
		d.Forwarded = 1
	}
	at := snowflakeTime(m.ID)
	if t, err := time.Parse(time.RFC3339Nano, m.Timestamp); err == nil {
		at = t.UnixMilli()
	}
	out.ID, out.Chat, out.Sender, out.SenderName, out.At = m.ID, m.ChannelID, m.Author.ID, a.senderName(m), at
	out.FromMe = m.Author.ID == a.me.ID
	out.Kind = "text"
	out.Text, d.Refs = a.render(m)
	a.guilds[m.GuildID].saw(m, out.SenderName)
	a.remember(m.Author)
	switch m.Type {
	case 0, 19, 20, 23:
	case 3:
		out.Text = a.callText(m)
	case 7:
		out.Text = "joined the server."
	case 6:
		out.Text = "pinned a message."
	case 8, 9, 10, 11:
		out.Text = "boosted the server."
	default:
		return out, nil, false
	}
	var urls []string
	if len(m.Attachments) > 0 {
		for i, at := range m.Attachments[:min(len(m.Attachments), filesPerMessage)] {
			file := fileOut(at, m.Flags)
			urls = append(urls, at.URL)
			if i == 0 {
				out.Kind, out.FileName, out.Media = file.Kind, file.FileName, file.Media
			} else {
				out.More = append(out.More, file)
			}
		}
	} else if len(m.Stickers) > 0 {
		s := m.Stickers[0]
		out.Kind, out.FileName = "sticker", s.Name
		switch s.FormatType {
		case 1, 2:
			urls = []string{"https://media.discordapp.net/stickers/" + s.ID + ".png?size=320"}
			out.Media = &mediaInfo{Mime: "image/png"}
		case 4:
			urls = []string{"https://media.discordapp.net/stickers/" + s.ID + ".gif?size=320"}
			out.Media = &mediaInfo{Mime: "image/gif"}
		}
		if out.Text == "" {
			out.Text = s.Name
		}
	}
	if m.Poll != nil {
		out.Kind, d.Poll = "poll", m.Poll.out()
		out.Text = strings.TrimSpace(out.Text + "\n" + m.Poll.Question.Text)
	}
	if len(m.Embeds) > 0 {
		d.Cards = cardsOf(m.Embeds)
	}
	if out.Text == "" && out.Media == nil && len(d.Cards) == 0 {
		return out, nil, false
	}
	out.Details, out.Pinned = d.orNil(), m.Pinned
	if len(out.Text) > 65536 {
		out.Text = out.Text[:65536]
	}
	if r := m.ReferencedMessage; r != nil {
		out.QuotedID, out.QuotedSender = r.ID, a.senderName(r)
		out.QuotedText, _ = a.render(r)
		if r.Author.ID == a.me.ID {
			out.QuotedSender = "You"
		}
		if out.QuotedText == "" && len(r.Attachments) > 0 {
			out.QuotedText = r.Attachments[0].Filename
		}
		if len(out.QuotedText) > 2000 {
			out.QuotedText = out.QuotedText[:2000]
		}
	} else if m.MessageReference != nil && m.Type == 19 {
		out.QuotedID = m.MessageReference.MessageID
	}
	if out.FromMe {
		out.Status = "sent"
		out.Nonce = string(m.Nonce)
	}
	for _, r := range m.Reactions {
		out.Reactions = append(out.Reactions, dcReactionOut{Emoji: r.Emoji.key(), Count: r.Count, Me: r.Me})
	}
	out.Mention = !out.FromMe && a.mentions(m)
	return out, urls, true
}

// mentions is whether a message calls the account: always in DMs, otherwise by name, role or @everyone.
func (a *dcAccount) mentions(m *dcMessage) bool {
	if m.GuildID == "" {
		_, private := a.privates[m.ChannelID]
		if private {
			return true
		}
	}
	for _, u := range m.Mentions {
		if u.ID == a.me.ID {
			return true
		}
	}
	if m.MentionEveryone {
		return true
	}
	if g := a.guilds[m.GuildID]; g != nil {
		for _, id := range m.MentionRoles {
			if contains(g.myRoles, id) {
				return true
			}
		}
	}
	return false
}

// storeMessages remembers attachment URLs and hands the messages over in one ingest.
func (a *dcAccount) storeMessages(ctx context.Context, kind string, list []dcMessage, chats []dcChatOut) bool {
	a.mu.Lock()
	out := make([]dcMessageOut, 0, len(list))
	urls := map[string]string{}
	for i := range list {
		msg, links, ok := a.convertMessage(&list[i])
		if !ok {
			continue
		}
		out = append(out, msg)
		for n, link := range links {
			urls[mediaName(msg.Chat, fileID(msg.ID, n))] = link
		}
	}
	a.mu.Unlock()
	if len(out) == 0 && len(chats) == 0 {
		return true
	}
	err := a.kv.transaction(ctx, func(ctx context.Context) error {
		for name, url := range urls {
			if err := putJSON(ctx, a.kv, name, dcStoredMedia{URL: url}, 0); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return false
	}
	payload := map[string]any{"kind": kind, "messages": out}
	if len(chats) > 0 {
		payload["chats"] = chats
	}
	return a.ingest(ctx, payload)
}

// knownChannel reports whether a channel is one Dar shows, and the chat to create for a new DM.
func (a *dcAccount) knownChannel(m *dcMessage) (bool, []dcChatOut) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if m.GuildID != "" {
		g := a.guilds[m.GuildID]
		if g == nil {
			return false, nil
		}
		c := g.channels[m.ChannelID]
		if c == nil || !g.mayView(c, a.me.ID) {
			return false, nil
		}
		c.LastMessageID = flexID(m.ID)
		return true, nil
	}
	c := a.privates[m.ChannelID]
	if c == nil {
		c = &dcChannel{ID: m.ChannelID, Type: channelDM, Recipients: []dcUser{m.Author}}
		a.privates[c.ID] = c
	}
	c.LastMessageID = flexID(m.ID)
	chat := a.privateChat(c)
	chat.Unread, chat.Mentions, chat.MutedUntil = nil, nil, nil
	return true, []dcChatOut{chat}
}

// ---- Gateway events ----

func (a *dcAccount) dispatch(ctx context.Context, event string, raw json.RawMessage) {
	if a.stopped.Load() {
		return
	}
	switch event {
	case "READY":
		a.ready(ctx, raw)
	case "VOICE_STATE_UPDATE":
		a.voiceStateUpdate(raw)
	case "VOICE_SERVER_UPDATE":
		a.voiceServerUpdate(raw)
	case "STREAM_CREATE", "STREAM_SERVER_UPDATE", "STREAM_DELETE":
		a.streamEvent(event, raw)
	case "CALL_CREATE", "CALL_UPDATE", "CALL_DELETE":
		a.callEvent(event, raw)
	case "READY_SUPPLEMENTAL", "PRESENCE_UPDATE", "TYPING_START":
		a.presenceEvent(event, raw)
	case "MESSAGE_CREATE":
		var m dcMessage
		if json.Unmarshal(raw, &m) != nil {
			return
		}
		if a.callMessage(ctx, m) {
			return
		}
		if ok, chats := a.knownChannel(&m); ok {
			a.storeMessages(ctx, "messages", []dcMessage{m}, chats)
		}
	case "MESSAGE_UPDATE":
		var m dcMessage
		if json.Unmarshal(raw, &m) != nil || a.callMessage(ctx, m) {
			return
		}
		// Discord also updates a message when its embeds are ready, a poll ends or it is pinned.
		base := chatMessage{ID: m.ID, Chat: m.ChannelID, Sender: m.Author.ID, FromMe: m.Author.ID == a.me.ID, At: time.Now().UnixMilli()}
		var out []chatMessage
		if _, ok := rawField(raw, "content"); ok && m.EditedTimestamp != nil {
			edit := base
			a.mu.Lock()
			text, refs := a.render(&m)
			a.mu.Unlock()
			edit.ID, edit.Kind, edit.Target, edit.Text = m.ID+"-edit", "edit", m.ID, text
			edit.Details = details{Refs: refs}.orNil()
			if edit.Text != "" || len(m.Attachments) > 0 {
				out = append(out, edit)
			}
		}
		var d details
		if _, ok := rawField(raw, "embeds"); ok {
			d.Cards = cardsOf(m.Embeds)
		}
		if _, ok := rawField(raw, "pinned"); ok {
			d.Pinned = &m.Pinned
		}
		if d.Poll = m.Poll.out(); d.Poll != nil || d.Cards != nil || d.Pinned != nil {
			out = append(out, base.change(m.ID, d))
		}
		if len(out) > 0 {
			a.ingest(ctx, map[string]any{"kind": "changes", "messages": out})
		}
	case "MESSAGE_POLL_VOTE_ADD", "MESSAGE_POLL_VOTE_REMOVE":
		var d struct {
			UserID    string `json:"user_id"`
			ChannelID string `json:"channel_id"`
			MessageID string `json:"message_id"`
			AnswerID  int    `json:"answer_id"`
		}
		if json.Unmarshal(raw, &d) != nil {
			return
		}
		choice := &vote{IDs: []string{strconv.Itoa(d.AnswerID)}, Delta: 1}
		if event == "MESSAGE_POLL_VOTE_REMOVE" {
			choice.Delta = -1
		}
		base := chatMessage{ID: d.MessageID, Chat: d.ChannelID, Sender: d.UserID, FromMe: d.UserID == a.me.ID, At: time.Now().UnixMilli()}
		a.ingest(ctx, map[string]any{"kind": "changes", "messages": []chatMessage{base.change(d.MessageID, details{Vote: choice})}})
	case "GUILD_MEMBERS_CHUNK":
		a.membersArrived(raw)
	case "GUILD_MEMBER_LIST_UPDATE":
		a.listArrived(raw)
	case "THREAD_CREATE", "THREAD_UPDATE", "THREAD_DELETE":
		a.threadEvent(ctx, event, raw)
	case "GUILD_EMOJIS_UPDATE", "GUILD_STICKERS_UPDATE":
		var d struct {
			GuildID  string      `json:"guild_id"`
			Emojis   []dcEmoji   `json:"emojis"`
			Stickers []dcSticker `json:"stickers"`
		}
		if json.Unmarshal(raw, &d) != nil {
			return
		}
		a.mu.Lock()
		if g := a.guilds[d.GuildID]; g != nil {
			if event == "GUILD_EMOJIS_UPDATE" {
				g.emojis = d.Emojis
			} else {
				g.stickers = d.Stickers
			}
		}
		a.mu.Unlock()
	case "MESSAGE_DELETE", "MESSAGE_DELETE_BULK":
		var d struct {
			ID        string   `json:"id"`
			IDs       []string `json:"ids"`
			ChannelID string   `json:"channel_id"`
		}
		if json.Unmarshal(raw, &d) != nil {
			return
		}
		ids := d.IDs
		if d.ID != "" {
			ids = append(ids, d.ID)
		}
		var out []chatMessage
		for _, id := range ids {
			out = append(out, chatMessage{ID: id + "-delete", Chat: d.ChannelID, At: time.Now().UnixMilli(), Kind: "revoke", Target: id})
		}
		if len(out) > 0 {
			a.ingest(ctx, map[string]any{"kind": "messages", "messages": out})
		}
	case "MESSAGE_REACTION_ADD", "MESSAGE_REACTION_REMOVE", "MESSAGE_REACTION_REMOVE_ALL", "MESSAGE_REACTION_REMOVE_EMOJI":
		var d struct {
			UserID    string  `json:"user_id"`
			ChannelID string  `json:"channel_id"`
			MessageID string  `json:"message_id"`
			Emoji     dcEmoji `json:"emoji"`
		}
		if json.Unmarshal(raw, &d) != nil {
			return
		}
		change := map[string]any{"chat": d.ChannelID, "id": d.MessageID, "emoji": d.Emoji.key(), "me": d.UserID == a.me.ID}
		switch event {
		case "MESSAGE_REACTION_ADD":
			change["delta"] = 1
		case "MESSAGE_REACTION_REMOVE":
			change["delta"] = -1
		case "MESSAGE_REACTION_REMOVE_ALL":
			change["clear"], change["emoji"] = true, ""
		default:
			change["clear"] = true
		}
		a.ingest(ctx, map[string]any{"kind": "reactions", "items": []any{change}})
	case "MESSAGE_ACK":
		var d struct {
			ChannelID string `json:"channel_id"`
			MessageID string `json:"message_id"`
		}
		if json.Unmarshal(raw, &d) == nil && d.ChannelID != "" {
			a.mu.Lock()
			a.reads[d.ChannelID] = readState{last: d.MessageID}
			a.mu.Unlock()
			a.ingest(ctx, map[string]any{"kind": "read", "chat": d.ChannelID})
		}
	case "CHANNEL_CREATE", "CHANNEL_UPDATE", "CHANNEL_DELETE":
		var c dcChannel
		if json.Unmarshal(raw, &c) != nil {
			return
		}
		a.mu.Lock()
		g := a.guilds[c.GuildID]
		switch {
		case g != nil && event == "CHANNEL_DELETE":
			delete(g.channels, c.ID)
		case g != nil:
			g.channels[c.ID] = &c
		case event != "CHANNEL_DELETE":
			a.privates[c.ID] = &c
		}
		a.mu.Unlock()
		if g != nil {
			a.syncGuild(ctx, g.id)
			a.emitVoice(false, g.id)
		} else if event != "CHANNEL_DELETE" {
			a.syncPrivates(ctx, []string{c.ID})
		}
	case "GUILD_CREATE", "GUILD_UPDATE":
		var g dcGuild
		if json.Unmarshal(raw, &g) != nil || g.Unavailable {
			return
		}
		a.mu.Lock()
		old := a.guilds[g.ID]
		s := newGuildState(g, len(a.guilds))
		if old != nil {
			s.order, s.myRoles, s.mutedUntil = old.order, old.myRoles, old.mutedUntil
			s.seen = old.seen
			s.notify, s.quietEveryone = old.notify, old.quietEveryone
			if event == "GUILD_UPDATE" {
				s.channels = old.channels
			} else {
				for id, c := range old.channels {
					if c.isThread() && s.channels[id] == nil {
						s.channels[id] = c
					}
				}
			}
			if event == "GUILD_UPDATE" || g.VoiceStates == nil {
				s.voice, s.nicks = old.voice, old.nicks
			}
		}
		for _, vs := range g.VoiceStates {
			vs.GuildID = g.ID
			a.setVoiceState(s, vs)
		}
		for _, m := range g.Members {
			if m.id() == a.me.ID {
				s.myRoles = m.Roles
			}
		}
		a.guilds[g.ID] = s
		a.mu.Unlock()
		a.ingest(ctx, map[string]any{"kind": "servers", "servers": a.serversOut()})
		a.syncGuild(ctx, g.ID)
		a.emitVoice(false, g.ID)
	case "GUILD_DELETE":
		var g dcGuild
		if json.Unmarshal(raw, &g) != nil || g.Unavailable {
			return
		}
		a.mu.Lock()
		delete(a.guilds, g.ID)
		call := a.call
		a.mu.Unlock()
		if call != nil && call.guildID == g.ID {
			call.end("disconnected", false)
		}
		a.ingest(ctx, map[string]any{"kind": "servers", "servers": a.serversOut(), "complete": true})
		a.emitVoice(false, g.ID)
	case "GUILD_ROLE_CREATE", "GUILD_ROLE_UPDATE", "GUILD_ROLE_DELETE":
		var d struct {
			GuildID string `json:"guild_id"`
			Role    dcRole `json:"role"`
			RoleID  string `json:"role_id"`
		}
		if json.Unmarshal(raw, &d) != nil {
			return
		}
		a.mu.Lock()
		g := a.guilds[d.GuildID]
		if g != nil {
			if event == "GUILD_ROLE_DELETE" {
				delete(g.roles, d.RoleID)
			} else {
				g.roles[d.Role.ID] = d.Role
			}
		}
		a.mu.Unlock()
		if g != nil {
			a.syncGuild(ctx, d.GuildID)
			a.emitVoice(false, d.GuildID)
		}
	case "GUILD_MEMBER_UPDATE":
		var d struct {
			GuildID string   `json:"guild_id"`
			User    dcUser   `json:"user"`
			Roles   []string `json:"roles"`
		}
		if json.Unmarshal(raw, &d) != nil || d.User.ID != a.me.ID {
			return
		}
		a.mu.Lock()
		g := a.guilds[d.GuildID]
		if g != nil {
			g.myRoles = d.Roles
		}
		a.mu.Unlock()
		if g != nil {
			a.syncGuild(ctx, d.GuildID)
			a.emitVoice(false, d.GuildID)
		}
	case "USER_GUILD_SETTINGS_UPDATE":
		var s guildSettings
		if json.Unmarshal(raw, &s) != nil {
			return
		}
		a.mu.Lock()
		a.applySettings([]guildSettings{s})
		a.mu.Unlock()
		if s.GuildID != nil && *s.GuildID != "" {
			a.ingest(ctx, map[string]any{"kind": "servers", "servers": a.serversOut()})
			a.syncGuild(ctx, *s.GuildID)
		} else {
			a.syncPrivates(ctx, nil)
		}
	case "RELATIONSHIP_ADD", "RELATIONSHIP_REMOVE":
		a.mu.Lock()
		if event == "RELATIONSHIP_ADD" {
			a.addRelationship(raw)
		} else {
			var rel struct {
				ID string `json:"id"`
			}
			if json.Unmarshal(raw, &rel) == nil {
				delete(a.friends, rel.ID)
				delete(a.relations, rel.ID)
			}
		}
		a.mu.Unlock()
	}
}
