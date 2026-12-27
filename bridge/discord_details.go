package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"time"
)

// What Discord messages carry besides text and files, and what Dar needs to write such messages:
// whom to mention, a server's emoji and stickers, and GIFs.

const embedsPerMessage = 5

type dcMedia struct {
	URL      string `json:"url"`
	ProxyURL string `json:"proxy_url"`
	Width    uint32 `json:"width"`
	Height   uint32 `json:"height"`
}

// link is where Discord keeps its own copy, so other sites never see Dar.
func (m *dcMedia) link() string {
	if m == nil {
		return ""
	}
	for _, link := range []string{m.ProxyURL, m.URL} {
		if discordPictureHost(link) {
			return link
		}
	}
	return ""
}

type dcEmbed struct {
	Type        string   `json:"type"`
	Title       string   `json:"title"`
	Description string   `json:"description"`
	URL         string   `json:"url"`
	Image       *dcMedia `json:"image"`
	Thumbnail   *dcMedia `json:"thumbnail"`
	Video       *dcMedia `json:"video"`
	Provider    *struct {
		Name string `json:"name"`
	} `json:"provider"`
	Author *struct {
		Name string `json:"name"`
	} `json:"author"`
	Fields []struct {
		Name  string `json:"name"`
		Value string `json:"value"`
	} `json:"fields"`
}

type dcPoll struct {
	Question struct {
		Text string `json:"text"`
	} `json:"question"`
	Answers []struct {
		ID    int `json:"answer_id"`
		Media struct {
			Text  string   `json:"text"`
			Emoji *dcEmoji `json:"emoji"`
		} `json:"poll_media"`
	} `json:"answers"`
	Expiry  *string `json:"expiry"`
	Many    bool    `json:"allow_multiselect"`
	Results *struct {
		Final  bool `json:"is_finalized"`
		Counts []struct {
			ID    int  `json:"id"`
			Count int  `json:"count"`
			Me    bool `json:"me_voted"`
		} `json:"answer_counts"`
	} `json:"results"`
}

// discordPictureHost is whether a picture comes from Discord itself.
func discordPictureHost(raw string) bool {
	if discordMediaHost(raw) {
		return true
	}
	u, err := url.Parse(raw)
	return err == nil && u.Scheme == "https" && strings.HasPrefix(u.Hostname(), "images-ext-") && strings.HasSuffix(u.Hostname(), ".discordapp.net")
}

func cut(text string, max int) string {
	if runes := []rune(text); len(runes) > max {
		return string(runes[:max-1]) + "…"
	}
	return text
}

func (e dcEmbed) card() (card, bool) {
	c := card{Kind: "link", URL: e.URL, Title: cut(e.Title, 300), Text: cut(e.Description, 2000)}
	if !strings.HasPrefix(c.URL, "https://") && !strings.HasPrefix(c.URL, "http://") {
		c.URL = ""
	}
	if e.Provider != nil {
		c.Site = cut(e.Provider.Name, 100)
	}
	if e.Author != nil && c.Title == "" {
		c.Title = cut(e.Author.Name, 300)
	}
	for _, f := range e.Fields {
		c.Text = cut(strings.TrimSpace(c.Text+"\n"+f.Name+": "+f.Value), 2000)
	}
	picture := e.Image
	if picture.link() == "" {
		picture = e.Thumbnail
	}
	if c.Image = picture.link(); c.Image != "" {
		c.Width, c.Height = picture.Width, picture.Height
	}
	switch e.Type {
	case "gifv":
		if c.Video = e.Video.link(); c.Video != "" {
			c.Kind, c.Width, c.Height = "gif", e.Video.Width, e.Video.Height
		}
	case "image":
		c.Kind = "image"
	}
	return c, c.Title != "" || c.Text != "" || c.Image != "" || c.Video != ""
}

func cardsOf(embeds []dcEmbed) []card {
	cards := []card{}
	for _, e := range embeds {
		if c, ok := e.card(); ok && len(cards) < embedsPerMessage {
			cards = append(cards, c)
		}
	}
	return cards
}

func (p *dcPoll) out() *poll {
	if p == nil {
		return nil
	}
	out := &poll{Max: 1}
	if p.Many {
		out.Max = 0
	}
	if p.Expiry != nil {
		if at, err := time.Parse(time.RFC3339Nano, *p.Expiry); err == nil {
			out.Ends = at.UnixMilli()
		}
	}
	for _, answer := range p.Answers {
		o := pollOption{ID: strconv.Itoa(answer.ID), Text: answer.Media.Text}
		if e := answer.Media.Emoji; e != nil && e.ID == nil {
			o.Text = strings.TrimSpace(e.Name + " " + o.Text)
		}
		if p.Results != nil {
			for _, c := range p.Results.Counts {
				if c.ID == answer.ID {
					o.Count, o.Me = c.Count, c.Me
				}
			}
		}
		out.Options = append(out.Options, o)
	}
	out.Closed = p.Results != nil && p.Results.Final
	return out
}

// forwarded puts the message inside a forward in place of the empty one around it.
func (m dcMessage) forwarded() (dcMessage, bool) {
	if m.MessageReference == nil || m.MessageReference.Type != 1 || len(m.Snapshots) == 0 {
		return m, false
	}
	s := m.Snapshots[0].Message
	m.Content, m.Attachments, m.Embeds, m.Stickers = s.Content, s.Attachments, s.Embeds, s.Stickers
	m.Mentions, m.Flags = append(m.Mentions, s.Mentions...), s.Flags
	return m, true
}

// marked is the text as Discord wants it: mentions, channels and custom emoji by ID.
func marked(text string, refs []ref) string {
	return markup(text, refs, func(r ref) string {
		if r.Kind == "everyone" {
			return r.token()
		}
		if !validSnowflake(r.ID) {
			return r.token()
		}
		switch r.Kind {
		case "role":
			return "<@&" + r.ID + ">"
		case "channel":
			return "<#" + r.ID + ">"
		case "emoji":
			if r.Animated {
				return "<a:" + r.Name + ":" + r.ID + ">"
			}
			return "<:" + r.Name + ":" + r.ID + ">"
		}
		return "<@" + r.ID + ">"
	})
}

func (p *poll) discord(question string) map[string]any {
	answers := []any{}
	for _, o := range p.Options {
		answers = append(answers, map[string]any{"poll_media": map[string]any{"text": o.Text}})
	}
	hours := p.Hours
	if hours <= 0 || hours > 768 {
		hours = 24
	}
	return map[string]any{"question": map[string]any{"text": question}, "answers": answers, "duration": hours, "allow_multiselect": p.Max != 1, "layout_type": 1}
}

// dcMark pins a message in its channel; Discord has no stars.
func (b *bridge) dcMark(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcTarget(raw)
	if err != nil {
		return nil, err
	}
	if p.Mark != "pin" {
		return nil, fail("unsupported", "Discord has no stars.")
	}
	method := http.MethodDelete
	if p.On {
		method = http.MethodPut
	}
	return map[string]any{}, a.api.do(ctx, method, "/channels/"+p.Chat+"/messages/pins/"+p.ID, nil, nil)
}

func (b *bridge) dcVote(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcTarget(raw)
	if err != nil {
		return nil, err
	}
	answers := p.Answers
	if answers == nil {
		answers = []string{}
	}
	return map[string]any{}, a.api.do(ctx, http.MethodPut, "/channels/"+p.Chat+"/polls/"+p.ID+"/answers/@me", map[string]any{"answer_ids": answers}, nil)
}

// members asks the gateway for a server's members whose names begin with a text; Discord does
// not give the whole list to a person's session.
func (a *dcAccount) members(ctx context.Context, guild, query string) []dcMember {
	g := a.gw.Load()
	if g == nil || query == "" {
		return nil
	}
	raw := make([]byte, 12)
	_, _ = rand.Read(raw)
	nonce, answer := hex.EncodeToString(raw), make(chan []dcMember, 1)
	a.mu.Lock()
	a.asked[nonce] = answer
	a.mu.Unlock()
	defer func() {
		a.mu.Lock()
		delete(a.asked, nonce)
		a.mu.Unlock()
	}()
	if g.send(ctx, 8, map[string]any{"guild_id": guild, "query": query, "limit": 10, "presences": false, "nonce": nonce}) != nil {
		return nil
	}
	select {
	case list := <-answer:
		return list
	case <-time.After(3 * time.Second):
	case <-ctx.Done():
	}
	return nil
}

func (a *dcAccount) membersArrived(raw json.RawMessage) {
	var chunk struct {
		Members []dcMember `json:"members"`
		Nonce   string     `json:"nonce"`
	}
	if json.Unmarshal(raw, &chunk) != nil {
		return
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	for _, m := range chunk.Members {
		if m.User != nil {
			a.users[m.User.ID] = *m.User
		}
	}
	if answer := a.asked[chunk.Nonce]; answer != nil {
		select {
		case answer <- chunk.Members:
		default:
		}
	}
}

// saw remembers who writes in a server, so that they can be offered before anything is typed.
func (g *guildState) saw(m *dcMessage, name string) {
	if g == nil || m.Author.ID == "" || m.Author.Bot && m.WebhookID != "" {
		return
	}
	if len(g.seen) > 200 {
		g.seen = map[string]string{}
	}
	g.seen[m.Author.ID] = name
}

// dcMentionable lists people, roles and channels whose names contain what was typed.
func (b *bridge) dcMentionable(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcTarget(raw)
	if err != nil {
		return nil, err
	}
	query := strings.ToLower(strings.TrimSpace(p.Query))
	a.mu.Lock()
	guild := a.guildOf(p.Chat)
	a.mu.Unlock()
	var found []dcMember
	if guild != "" {
		found = a.members(ctx, guild, p.Query)
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	refs := []ref{}
	add := func(kind, id, name string, also ...string) {
		match := query == ""
		for _, n := range append(also, name) {
			match = match || strings.Contains(strings.ToLower(n), query)
		}
		if match && name != "" && len(refs) < 60 {
			refs = addRef(refs, ref{Kind: kind, ID: id, Name: name})
		}
	}
	g := a.guilds[guild]
	if g == nil {
		if c := a.privates[p.Chat]; c != nil {
			for _, id := range c.RecipientIDs {
				add("user", id, a.users[id].name(), a.users[id].Username)
			}
			for _, u := range c.Recipients {
				add("user", u.ID, u.name(), u.Username)
			}
		}
		return map[string]any{"items": refs}, nil
	}
	for _, m := range found {
		if m.User == nil {
			continue
		}
		name := m.User.name()
		if m.Nick != nil && *m.Nick != "" {
			name = *m.Nick
		}
		add("user", m.User.ID, name, m.User.name(), m.User.Username)
	}
	for id, name := range g.seen {
		if id != a.me.ID {
			add("user", id, name, a.users[id].Username)
		}
	}
	mayAll := false
	if c := g.channels[p.Chat]; c != nil {
		mayAll = g.permissions(c, a.me.ID)&permMentionAll != 0
	}
	if mayAll {
		add("everyone", "everyone", "everyone")
		add("everyone", "here", "here")
	}
	for _, r := range g.roles {
		if r.ID != g.id && (r.Mentionable || mayAll) {
			add("role", r.ID, r.Name)
		}
	}
	for _, c := range g.channels {
		if (c.Type == channelText || c.Type == channelNews || c.Type == channelVoice) && g.permissions(c, a.me.ID)&permView != 0 {
			add("channel", c.ID, c.Name)
		}
	}
	order := map[string]int{"user": 0, "everyone": 1, "role": 2, "channel": 3}
	sort.SliceStable(refs, func(i, j int) bool {
		if refs[i].Kind != refs[j].Kind {
			return order[refs[i].Kind] < order[refs[j].Kind]
		}
		return strings.ToLower(refs[i].Name) < strings.ToLower(refs[j].Name)
	})
	return map[string]any{"items": refs}, nil
}

func (a *dcAccount) guildOf(channel string) string {
	for id, g := range a.guilds {
		if g.channels[channel] != nil {
			return id
		}
	}
	return ""
}

type expression struct {
	ID       string `json:"id"`
	Name     string `json:"name"`
	Server   string `json:"server"`
	Animated bool   `json:"animated,omitempty"`
	Format   int    `json:"format,omitempty"` // of stickers: 1 PNG, 2 APNG, 3 Lottie, 4 GIF
}

// dcExpressions lists the emoji and stickers the account may use in a chat: this server's, and
// with Nitro every server's.
func (b *bridge) dcExpressions(_ context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcTarget(raw)
	if err != nil {
		return nil, err
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	here, nitro := a.guildOf(p.Chat), a.me.Premium > 0
	guilds := make([]*guildState, 0, len(a.guilds))
	for id, g := range a.guilds {
		if id == here || nitro {
			guilds = append(guilds, g)
		}
	}
	sort.Slice(guilds, func(i, j int) bool {
		if (guilds[i].id == here) != (guilds[j].id == here) {
			return guilds[i].id == here
		}
		return guilds[i].order < guilds[j].order
	})
	emoji, stickers := []expression{}, []expression{}
	for _, g := range guilds {
		for _, e := range g.emojis {
			if e.ID == nil || e.Available != nil && !*e.Available || e.Animated && !nitro {
				continue
			}
			emoji = append(emoji, expression{ID: *e.ID, Name: e.Name, Server: g.name, Animated: e.Animated})
		}
		for _, s := range g.stickers {
			if s.Available == nil || *s.Available {
				stickers = append(stickers, expression{ID: s.ID, Name: s.Name, Server: g.name, Format: s.FormatType})
			}
		}
	}
	return map[string]any{"emoji": emoji, "stickers": stickers}, nil
}

// dcGifs searches GIFs the way Discord's own picker does; without a query it lists popular ones.
func (b *bridge) dcGifs(ctx context.Context, raw json.RawMessage) (any, error) {
	a, p, err := b.dcTarget(raw)
	if err != nil {
		return nil, err
	}
	path := "/gifs/trending-gifs?"
	args := url.Values{"media_format": {"mp4"}, "provider": {"tenor"}, "locale": {"en-US"}}
	if query := strings.TrimSpace(p.Query); query != "" {
		path = "/gifs/search?"
		args.Set("q", cut(query, 100))
	}
	var list []struct {
		Title  string `json:"title"`
		URL    string `json:"url"`
		Src    string `json:"src"`
		Width  uint32 `json:"width"`
		Height uint32 `json:"height"`
	}
	if err = a.api.do(ctx, http.MethodGet, path+args.Encode(), nil, &list); err != nil {
		return nil, err
	}
	items := []card{}
	for _, g := range list {
		if strings.HasPrefix(g.Src, "//") {
			g.Src = "https:" + g.Src
		}
		if strings.HasPrefix(g.URL, "https://") && strings.HasPrefix(g.Src, "https://") && len(items) < 50 {
			items = append(items, card{Kind: "gif", URL: g.URL, Title: cut(g.Title, 200), Video: g.Src, Width: g.Width, Height: g.Height})
		}
	}
	return map[string]any{"items": items}, nil
}
