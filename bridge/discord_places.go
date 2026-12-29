package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Discord's threads and forums, who is in a server, profiles, friend requests, a server's
// notification settings, and Discord's own search.

const (
	channelNewsThread    = 10
	channelThread        = 11
	channelPrivateThread = 12
	channelForum         = 15
	channelMedia         = 16

	keyDiscordThreads = "discord/threads"
	// keptThreads is how many followed threads an account remembers, the newest first.
	keptThreads = 200
	postsPage   = 25
)

func (c *dcChannel) isThread() bool {
	return c.Type == channelNewsThread || c.Type == channelThread || c.Type == channelPrivateThread
}

func (c *dcChannel) isForum() bool { return c.Type == channelForum || c.Type == channelMedia }

// home is the channel whose permissions and category count: a thread has those of its channel.
func (g *guildState) home(c *dcChannel) *dcChannel {
	if c.isThread() && c.ParentID != nil {
		if parent := g.channels[*c.ParentID]; parent != nil {
			return parent
		}
	}
	return c
}

func (g *guildState) mayView(c *dcChannel, me string) bool {
	return g.permissions(g.home(c), me)&permView != 0
}

// ---- Threads that are followed ----

// restoreThreads puts the threads the account followed back into their servers; READY only has
// the ones that are active. Call with a.mu held.
func (a *dcAccount) restoreThreads(kept []dcChannel) {
	for i := range kept {
		c := kept[i]
		if g := a.guilds[c.GuildID]; g != nil && g.channels[c.ID] == nil && g.home(&c) != &c {
			g.channels[c.ID] = &c
		}
	}
}

func (a *dcAccount) keepThreads(ctx context.Context) {
	a.mu.Lock()
	var kept []dcChannel
	for _, g := range a.guilds {
		for _, c := range g.channels {
			if c.isThread() {
				kept = append(kept, dcChannel{ID: c.ID, Type: c.Type, GuildID: g.id, Name: c.Name, ParentID: c.ParentID, LastMessageID: c.LastMessageID})
			}
		}
	}
	a.mu.Unlock()
	sort.Slice(kept, func(i, j int) bool {
		return snowflakeLess(string(kept[j].LastMessageID), string(kept[i].LastMessageID))
	})
	_ = putJSON(ctx, a.kv, keyDiscordThreads, kept[:min(len(kept), keptThreads)], 0)
}

// followThread makes a thread one of the chats.
func (a *dcAccount) followThread(ctx context.Context, c dcChannel) error {
	a.mu.Lock()
	var g *guildState
	if c.ParentID != nil {
		if c.GuildID == "" {
			c.GuildID = a.guildOf(*c.ParentID)
		}
		g = a.guilds[c.GuildID]
	}
	ok := g != nil && c.isThread() && g.home(&c) != &c && g.mayView(&c, a.me.ID)
	if ok {
		g.channels[c.ID] = &c
	}
	a.mu.Unlock()
	if !ok {
		return fail("notFound", "This thread can't be opened here.")
	}
	a.keepThreads(ctx)
	a.syncGuild(ctx, c.GuildID)
	return nil
}

func (a *dcAccount) dropThread(ctx context.Context, id string) {
	a.mu.Lock()
	guild := a.guildOf(id)
	if g := a.guilds[guild]; g != nil {
		delete(g.channels, id)
	}
	a.mu.Unlock()
	if guild != "" {
		a.keepThreads(ctx)
		a.syncGuild(ctx, guild)
	}
}

// threadEvent follows a thread the account is in, and keeps the followed ones up to date.
func (a *dcAccount) threadEvent(ctx context.Context, event string, raw json.RawMessage) {
	var c struct {
		dcChannel
		OwnerID string           `json:"owner_id"`
		Member  *json.RawMessage `json:"member"`
	}
	if json.Unmarshal(raw, &c) != nil {
		return
	}
	if event == "THREAD_DELETE" {
		a.dropThread(ctx, c.ID)
		return
	}
	a.mu.Lock()
	known := false
	if g := a.guilds[c.GuildID]; g != nil {
		known = g.channels[c.ID] != nil
	}
	mine := c.OwnerID == a.me.ID || c.Member != nil
	a.mu.Unlock()
	if known || mine {
		_ = a.followThread(ctx, c.dcChannel)
	}
}

// ---- Changing ----

func (b *bridge) dcManaged(raw json.RawMessage) (*dcAccount, manageParams, error) {
	p, err := decode[manageParams](raw)
	if err != nil {
		return nil, p, err
	}
	a, err := b.discordRunning(p.Account)
	if err != nil {
		return nil, p, err
	}
	for _, id := range []string{p.Chat, p.Server, p.User, p.Message} {
		if id != "" && !validSnowflake(id) {
			return nil, p, fail("invalidInput", "Unknown chat, server or person.")
		}
	}
	return a, p, nil
}

func (b *bridge) dcManage(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcManaged(raw)
	if err != nil {
		return nil, err
	}
	name, done := strings.TrimSpace(p.Name), map[string]any{}
	switch p.Action {
	case "createThread", "createPost":
		if name == "" || len([]rune(name)) > 100 || p.Chat == "" {
			return nil, fail("invalidInput", "It needs a name of up to 100 letters.")
		}
		path, body := "/channels/"+p.Chat+"/threads", map[string]any{"name": name, "auto_archive_duration": 4320}
		switch {
		case p.Action == "createPost":
			text := strings.TrimSpace(p.Text)
			if text == "" || len([]rune(text)) > 4000 {
				return nil, fail("invalidInput", "Write the post first.")
			}
			body["message"] = map[string]any{"content": text}
		case p.Message != "":
			path = "/channels/" + p.Chat + "/messages/" + p.Message + "/threads"
		default:
			body["type"] = channelThread
		}
		var c dcChannel
		if err = a.api.do(ctx, http.MethodPost, path, body, &c); err != nil {
			return nil, err
		}
		done["chat"] = c.ID
		return done, a.followThread(ctx, c)
	case "openThread":
		a.mu.Lock()
		known := a.guildOf(p.Chat) != ""
		a.mu.Unlock()
		done["chat"] = p.Chat
		if known {
			return done, nil
		}
		var c dcChannel
		if err = a.api.do(ctx, http.MethodGet, "/channels/"+p.Chat, nil, &c); err != nil {
			return nil, err
		}
		return done, a.followThread(ctx, c)
	case "leaveThread":
		err = a.api.do(ctx, http.MethodDelete, "/channels/"+p.Chat+"/thread-members/@me", nil, nil)
		if err == nil {
			a.dropThread(ctx, p.Chat)
		}
		return done, err
	case "addFriend":
		if p.User != "" {
			return done, a.relate(ctx, http.MethodPut, p.User, map[string]any{})
		}
		if name == "" || len(name) > 64 {
			return nil, fail("invalidInput", "Whose user name?")
		}
		return done, a.relate(ctx, http.MethodPost, "", map[string]any{"username": strings.TrimPrefix(name, "@"), "discriminator": nil})
	case "acceptFriend":
		return done, a.relate(ctx, http.MethodPut, p.User, map[string]any{})
	case "block":
		return done, a.relate(ctx, http.MethodPut, p.User, map[string]any{"type": 2})
	case "removeFriend", "unblock":
		return done, a.relate(ctx, http.MethodDelete, p.User, nil)
	case "serverSettings":
		if p.Server == "" {
			return nil, fail("invalidInput", "Unknown server.")
		}
		level, ok := map[string]int{"all": 0, "mentions": 1, "none": 2}[p.Notify]
		if !ok {
			return nil, fail("invalidInput", "Choose what to hear about.")
		}
		config := map[string]any{"selected_time_window": -1, "end_time": nil}
		if p.Seconds > 0 {
			end := time.Now().Add(time.Duration(p.Seconds) * time.Second).UTC()
			config = map[string]any{"selected_time_window": p.Seconds, "end_time": end.Format(time.RFC3339)}
		}
		body := map[string]any{"message_notifications": level, "muted": p.Seconds != 0, "mute_config": config, "suppress_everyone": p.On}
		return done, a.api.do(ctx, http.MethodPatch, "/users/@me/guilds/"+p.Server+"/settings", body, nil)
	case "leaveServer":
		if p.Server == "" {
			return nil, fail("invalidInput", "Unknown server.")
		}
		return done, a.api.do(ctx, http.MethodDelete, "/users/@me/guilds/"+p.Server, map[string]any{"lurking": false}, nil)
	}
	return nil, fail("unsupported", "Discord has nothing like this.")
}

func (a *dcAccount) relate(ctx context.Context, method, user string, body any) error {
	path := "/users/@me/relationships"
	if method != http.MethodPost {
		if user == "" {
			return fail("invalidInput", "Unknown person.")
		}
		path += "/" + user
	}
	return a.api.do(ctx, method, path, body, nil)
}

// ---- Reading ----

type dcPerson struct {
	ID    string `json:"id"`
	Name  string `json:"name"`
	State string `json:"state,omitempty"`
	Bot   bool   `json:"bot,omitempty"`
}

type dcPeople struct {
	Name   string     `json:"name"`
	Count  int        `json:"count"`
	People []dcPerson `json:"people"`
}

type dcPost struct {
	ID       string `json:"id"`
	Name     string `json:"name"`
	Author   string `json:"author,omitempty"`
	Text     string `json:"text,omitempty"`
	Count    int    `json:"count"`
	At       int64  `json:"at"`
	Archived bool   `json:"archived,omitempty"`
}

func (b *bridge) dcLook(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcManaged(raw)
	if err != nil {
		return nil, err
	}
	switch p.Action {
	case "members":
		return a.memberList(ctx, p.Chat)
	case "profile":
		return a.profile(ctx, p.User, p.Server)
	case "posts":
		return a.posts(ctx, p.Chat, p.Offset)
	case "requests":
		return a.requests(), nil
	case "search":
		return a.search(ctx, p)
	case "serverSettings":
		a.mu.Lock()
		defer a.mu.Unlock()
		g := a.guilds[p.Server]
		if g == nil {
			return nil, fail("notFound", "Dar does not know this server.")
		}
		notify := "all"
		switch g.notify {
		case 1:
			notify = "mentions"
		case 2:
			notify = "none"
		}
		return map[string]any{"notify": notify, "quietEveryone": g.quietEveryone, "mutedUntil": g.mutedUntil, "owner": g.ownerID == a.me.ID}, nil
	}
	return nil, fail("unsupported", "Discord has nothing like this.")
}

// memberList is who can see a channel, by role, as Discord shows it: the first hundred people. For
// a direct message it is the people in it.
func (a *dcAccount) memberList(ctx context.Context, chat string) (any, error) {
	a.mu.Lock()
	guild := a.guildOf(chat)
	g := a.guilds[guild]
	if g == nil {
		defer a.mu.Unlock()
		c := a.privates[chat]
		if c == nil {
			return nil, fail("notFound", "Dar does not know this chat.")
		}
		list := dcPeople{Name: "Members", People: []dcPerson{{ID: a.me.ID, Name: a.me.name()}}}
		for _, id := range c.RecipientIDs {
			list.People = append(list.People, dcPerson{ID: id, Name: a.users[id].name(), Bot: a.users[id].Bot})
		}
		for _, u := range c.Recipients {
			if !contains(c.RecipientIDs, u.ID) {
				list.People = append(list.People, dcPerson{ID: u.ID, Name: u.name(), Bot: u.Bot})
			}
		}
		list.Count = len(list.People)
		return map[string]any{"groups": []dcPeople{list}, "total": list.Count, "online": 0}, nil
	}
	if c := g.channels[chat]; c != nil {
		chat = g.home(c).ID
	}
	answer := make(chan json.RawMessage, 1)
	a.lists[guild] = answer
	a.mu.Unlock()
	defer func() {
		a.mu.Lock()
		if a.lists[guild] == answer {
			delete(a.lists, guild)
		}
		a.mu.Unlock()
	}()
	gw := a.gw.Load()
	if gw == nil {
		return nil, fail("unreachable", "Dar could not reach Discord.")
	}
	a.watching.add(guild)
	wanted := map[string]any{"typing": true, "activities": false, "threads": false, "channels": map[string]any{chat: [][]int{{0, 99}}}}
	if err := gw.send(ctx, 37, map[string]any{"subscriptions": map[string]any{guild: wanted}}); err != nil {
		return nil, fail("unreachable", "Dar could not reach Discord.")
	}
	select {
	case raw := <-answer:
		a.mu.Lock()
		defer a.mu.Unlock()
		return a.readList(g, raw), nil
	case <-time.After(6 * time.Second):
		return nil, fail("infoFailed", "Discord did not send who is here.")
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (a *dcAccount) listArrived(raw json.RawMessage) {
	var d struct {
		GuildID string `json:"guild_id"`
		Ops     []struct {
			Op string `json:"op"`
		} `json:"ops"`
	}
	if json.Unmarshal(raw, &d) != nil || len(d.Ops) == 0 || d.Ops[0].Op != "SYNC" {
		return
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	if answer := a.lists[d.GuildID]; answer != nil {
		select {
		case answer <- raw:
		default:
		}
	}
}

// readList turns Discord's list into groups. Call with a.mu held.
func (a *dcAccount) readList(g *guildState, raw json.RawMessage) any {
	var d struct {
		Groups []struct {
			ID    string `json:"id"`
			Count int    `json:"count"`
		} `json:"groups"`
		MemberCount int `json:"member_count"`
		OnlineCount int `json:"online_count"`
		Ops         []struct {
			Op    string `json:"op"`
			Items []struct {
				Group *struct {
					ID string `json:"id"`
				} `json:"group"`
				Member *struct {
					dcMember
					Presence dcPresence `json:"presence"`
				} `json:"member"`
			} `json:"items"`
		} `json:"ops"`
	}
	_ = json.Unmarshal(raw, &d)
	counts := map[string]int{}
	for _, group := range d.Groups {
		counts[group.ID] = group.Count
	}
	groups := []dcPeople{}
	for _, op := range d.Ops {
		if op.Op != "SYNC" {
			continue
		}
		for _, item := range op.Items {
			if item.Group != nil {
				name := g.roles[item.Group.ID].Name
				switch item.Group.ID {
				case "online":
					name = "Online"
				case "offline":
					name = "Offline"
				}
				groups = append(groups, dcPeople{Name: name, Count: counts[item.Group.ID], People: []dcPerson{}})
				continue
			}
			if item.Member == nil || item.Member.User == nil || len(groups) == 0 {
				continue
			}
			u := *item.Member.User
			a.remember(u)
			name := u.name()
			if item.Member.Nick != nil && *item.Member.Nick != "" {
				name = *item.Member.Nick
			}
			last := &groups[len(groups)-1]
			last.People = append(last.People, dcPerson{ID: u.ID, Name: name, State: item.Member.Presence.Status, Bot: u.Bot})
		}
	}
	return map[string]any{"groups": groups, "total": d.MemberCount, "online": d.OnlineCount}
}

func (a *dcAccount) profile(ctx context.Context, user, server string) (any, error) {
	if user == "" {
		return nil, fail("invalidInput", "Unknown person.")
	}
	path := "/users/" + user + "/profile?with_mutual_guilds=true&with_mutual_friends=false&with_mutual_friends_count=true"
	if server != "" {
		path += "&guild_id=" + server
	}
	var d struct {
		User struct {
			dcUser
			Bio string `json:"bio"`
		} `json:"user"`
		UserProfile struct {
			Bio      string `json:"bio"`
			Pronouns string `json:"pronouns"`
		} `json:"user_profile"`
		Accounts []struct {
			Type string `json:"type"`
			Name string `json:"name"`
		} `json:"connected_accounts"`
		Member *struct {
			Nick     *string  `json:"nick"`
			Roles    []string `json:"roles"`
			JoinedAt string   `json:"joined_at"`
		} `json:"guild_member"`
		MutualGuilds []struct {
			ID string `json:"id"`
		} `json:"mutual_guilds"`
		MutualFriends int `json:"mutual_friends_count"`
	}
	if err := a.api.do(ctx, http.MethodGet, path, nil, &d); err != nil {
		return nil, err
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	a.remember(d.User.dcUser)
	bio := d.UserProfile.Bio
	if bio == "" {
		bio = d.User.Bio
	}
	servers, roles, accounts := []string{}, []string{}, []string{}
	for _, m := range d.MutualGuilds {
		if g := a.guilds[m.ID]; g != nil {
			servers = append(servers, g.name)
		}
	}
	out := map[string]any{"id": d.User.ID, "name": d.User.name(), "username": d.User.Username, "bot": d.User.Bot, "pronouns": d.UserProfile.Pronouns,
		"bio": cut(bio, 1000), "since": snowflakeTime(d.User.ID), "mutualFriends": d.MutualFriends, "me": d.User.ID == a.me.ID}
	if g := a.guilds[server]; g != nil && d.Member != nil {
		for _, id := range d.Member.Roles {
			if name := g.roles[id].Name; name != "" {
				roles = append(roles, name)
			}
		}
		if d.Member.Nick != nil {
			out["nick"] = *d.Member.Nick
		}
		if at, err := time.Parse(time.RFC3339Nano, d.Member.JoinedAt); err == nil {
			out["joined"] = at.UnixMilli()
		}
	}
	for _, account := range d.Accounts {
		accounts = append(accounts, account.Type+": "+account.Name)
	}
	out["servers"], out["roles"], out["accounts"] = servers, roles, accounts
	out["relation"] = relationName(a.relations[d.User.ID])
	return out, nil
}

func relationName(kind int) string {
	return map[int]string{1: "friend", 2: "blocked", 3: "incoming", 4: "outgoing"}[kind]
}

// requests are the friend requests that wait, and who is blocked.
func (a *dcAccount) requests() any {
	a.mu.Lock()
	defer a.mu.Unlock()
	lists := map[string][]dcPerson{"incoming": {}, "outgoing": {}, "blocked": {}}
	for id, kind := range a.relations {
		if name := relationName(kind); lists[name] != nil {
			lists[name] = append(lists[name], dcPerson{ID: id, Name: a.users[id].name()})
		}
	}
	for _, list := range lists {
		sort.Slice(list, func(i, j int) bool { return strings.ToLower(list[i].Name) < strings.ToLower(list[j].Name) })
	}
	return lists
}

// posts are the threads of a channel or the posts of a forum, those with the latest messages first.
func (a *dcAccount) posts(ctx context.Context, chat string, offset int) (any, error) {
	if chat == "" || offset < 0 {
		return nil, fail("invalidInput", "Unknown channel.")
	}
	type found struct {
		Threads []struct {
			dcChannel
			OwnerID      string `json:"owner_id"`
			MessageCount int    `json:"message_count"`
			Metadata     struct {
				Archived bool `json:"archived"`
			} `json:"thread_metadata"`
		} `json:"threads"`
		HasMore bool        `json:"has_more"`
		First   []dcMessage `json:"first_messages"`
	}
	fetch := func(archived bool, offset int) (found, error) {
		var f found
		query := url.Values{"archived": {strconv.FormatBool(archived)}, "sort_by": {"last_message_time"}, "sort_order": {"desc"},
			"limit": {strconv.Itoa(postsPage)}, "offset": {strconv.Itoa(offset)}}
		return f, a.api.do(ctx, http.MethodGet, "/channels/"+chat+"/threads/search?"+query.Encode(), nil, &f)
	}
	var pages []found
	if offset == 0 {
		// The active ones are few; they all come first.
		active, err := fetch(false, 0)
		if err != nil {
			return nil, err
		}
		pages = append(pages, active)
	}
	old, err := fetch(true, offset)
	if err != nil {
		return nil, err
	}
	pages = append(pages, old)
	a.mu.Lock()
	defer a.mu.Unlock()
	items := []dcPost{}
	for _, page := range pages {
		first := map[string]*dcMessage{}
		for i := range page.First {
			first[page.First[i].ChannelID] = &page.First[i]
		}
		for _, t := range page.Threads {
			post := dcPost{ID: t.ID, Name: t.Name, Author: a.users[t.OwnerID].name(), Count: t.MessageCount, At: snowflakeTime(string(t.LastMessageID)), Archived: t.Metadata.Archived}
			if post.At == 0 {
				post.At = snowflakeTime(t.ID)
			}
			if m := first[t.ID]; m != nil {
				text, _ := a.render(m)
				post.Text, post.Author = cut(text, 300), a.senderName(m)
			}
			items = append(items, post)
		}
	}
	return map[string]any{"items": items, "next": offset + len(old.Threads), "more": old.HasMore}, nil
}

// search looks for messages at Discord, which also has those Dar never loaded.
func (a *dcAccount) search(ctx context.Context, p manageParams) (any, error) {
	text := strings.TrimSpace(p.Text)
	if text == "" || len([]rune(text)) > 200 || p.Offset < 0 || p.Offset > 5000 {
		return nil, fail("invalidInput", "What should Discord look for?")
	}
	query := url.Values{"content": {text}, "offset": {strconv.Itoa(p.Offset)}}
	path := "/channels/" + p.Chat + "/messages/search?"
	a.mu.Lock()
	server := p.Server
	if server == "" {
		server = a.guildOf(p.Chat)
	}
	a.mu.Unlock()
	if server != "" {
		path = "/guilds/" + server + "/messages/search?"
		if p.Chat != "" {
			query.Set("channel_id", p.Chat)
		}
	} else if p.Chat == "" {
		return nil, fail("invalidInput", "Unknown chat.")
	}
	var d struct {
		Total    int           `json:"total_results"`
		Messages [][]dcMessage `json:"messages"`
	}
	if err := a.api.do(ctx, http.MethodGet, path+query.Encode(), nil, &d); err != nil {
		return nil, err
	}
	type hit struct {
		Chat    string       `json:"chat"`
		Name    string       `json:"name"`
		Message dcMessageOut `json:"message"`
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	items, count := []hit{}, 0
	for _, near := range d.Messages {
		count++
		for i := range near {
			m := &near[i]
			if len(near) > 1 && !strings.Contains(strings.ToLower(m.Content), strings.ToLower(text)) {
				continue
			}
			m.GuildID = server
			if out, _, ok := a.convertMessage(m); ok {
				items = append(items, hit{Chat: m.ChannelID, Name: a.channelName(m.ChannelID), Message: out})
				break
			}
		}
	}
	return map[string]any{"items": items, "total": d.Total, "next": p.Offset + count, "more": p.Offset+count < d.Total && count > 0}, nil
}
