package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"sort"
	"strings"
	"time"

	"go.mau.fi/whatsmeow/proto/waE2E"
	"go.mau.fi/whatsmeow/proto/waWeb"
	"go.mau.fi/whatsmeow/types"
	"google.golang.org/protobuf/proto"
)

// details is what a message carries besides its text and files. Both platforms fill it, and it is
// what the runtime sends back when Dar writes such a message.
type details struct {
	Refs      []ref  `json:"refs,omitempty"`
	Forwarded uint32 `json:"forwarded,omitempty"` // how many times, as far as the platform says
	// Cards are link previews and embeds. An empty list says that there are none any more.
	Cards  []card   `json:"cards,omitzero"`
	Poll   *poll    `json:"poll,omitempty"`
	Place  *place   `json:"place,omitempty"`
	People []people `json:"people,omitempty"`
	// The rest changes a message that is there already.
	Vote        *vote `json:"vote,omitempty"`
	Starred     *bool `json:"starred,omitempty"`
	Pinned      *bool `json:"pinned,omitempty"`
	PinnedUntil int64 `json:"pinnedUntil,omitempty"` // Unix ms; 0 for as long as it stays
	// Expires is when the message disappears, in Unix ms.
	Expires int64 `json:"expires,omitempty"`
}

// ref is something a text names: "@name", "#name" or ":name:" in the text stands for an ID.
type ref struct {
	Kind     string `json:"kind"` // user, role, everyone, channel, emoji
	ID       string `json:"id"`
	Name     string `json:"name"`
	Animated bool   `json:"animated,omitempty"`
}

type card struct {
	Kind  string `json:"kind"` // link, image, gif
	URL   string `json:"url"`
	Title string `json:"title,omitempty"`
	Text  string `json:"text,omitempty"`
	Site  string `json:"site,omitempty"`
	// Image and Video are where the runtime fetches them; Thumb is a small JPEG that came along.
	Image  string `json:"image,omitempty"`
	Video  string `json:"video,omitempty"`
	Thumb  []byte `json:"thumb,omitempty"`
	Width  uint32 `json:"width,omitempty"`
	Height uint32 `json:"height,omitempty"`
}

type poll struct {
	Options []pollOption `json:"options"`
	Max     uint32       `json:"max,omitempty"` // how many may be chosen; 0 for any number
	Ends    int64        `json:"ends,omitempty"`
	Closed  bool         `json:"closed,omitempty"`
	Hours   int          `json:"hours,omitempty"` // only when sending to Discord
}

type pollOption struct {
	ID    string `json:"id"`
	Text  string `json:"text"`
	Count int    `json:"count,omitempty"`
	Me    bool   `json:"me,omitempty"`
}

// vote is one person's whole choice (WhatsApp), or one answer more or less (Discord, with Delta).
type vote struct {
	IDs   []string `json:"ids"`
	Delta int      `json:"delta,omitempty"`
}

type place struct {
	Lat     float64 `json:"lat"`
	Lon     float64 `json:"lon"`
	Address string  `json:"address,omitempty"`
	Live    bool    `json:"live,omitempty"`
	Thumb   []byte  `json:"thumb,omitempty"`
}

type people struct {
	Name   string   `json:"name"`
	Phones []string `json:"phones,omitempty"`
}

// thumbLimit keeps the small pictures inside messages small; larger ones are left out.
const thumbLimit = 24 << 10

func (d details) empty() bool {
	return len(d.Refs) == 0 && d.Forwarded == 0 && len(d.Cards) == 0 && d.Poll == nil && d.Place == nil && len(d.People) == 0 && d.Expires == 0
}

// orNil leaves details out of a message that has none.
func (d details) orNil() *details {
	if d.empty() {
		return nil
	}
	return &d
}

func (r ref) token() string {
	switch r.Kind {
	case "channel":
		return "#" + r.Name
	case "emoji":
		return ":" + r.Name + ":"
	}
	return "@" + r.Name
}

func addRef(refs []ref, r ref) []ref {
	for _, known := range refs {
		if known.Kind == r.Kind && known.ID == r.ID {
			return refs
		}
	}
	return append(refs, r)
}

// markup writes a text's refs the way the platform wants them. The longest name wins where one
// begins like another.
func markup(text string, refs []ref, write func(ref) string) string {
	refs = append([]ref(nil), refs...)
	sort.SliceStable(refs, func(i, j int) bool { return len(refs[i].Name) > len(refs[j].Name) })
	var out strings.Builder
next:
	for text != "" {
		start := strings.IndexAny(text, "@#:")
		if start < 0 {
			break
		}
		out.WriteString(text[:start])
		text = text[start:]
		for _, r := range refs {
			if r.Name != "" && strings.HasPrefix(text, r.token()) {
				out.WriteString(write(r))
				text = text[len(r.token()):]
				continue next
			}
		}
		out.WriteString(text[:1])
		text = text[1:]
	}
	out.WriteString(text)
	return out.String()
}

// ---- WhatsApp ----

// pollOptionID is how a poll's votes name an option: by its hash.
func pollOptionID(hash []byte) string { return hex.EncodeToString(hash[:min(len(hash), 12)]) }

func pollOf(msg *waE2E.Message) *waE2E.PollCreationMessage {
	for _, p := range []*waE2E.PollCreationMessage{
		msg.GetPollCreationMessage(), msg.GetPollCreationMessageV2(), msg.GetPollCreationMessageV3(),
		msg.GetPollCreationMessageV4().GetMessage().GetPollCreationMessage(), msg.GetPollCreationMessageV5(), msg.GetPollCreationMessageV6(),
	} {
		if p != nil {
			return p
		}
	}
	return nil
}

func contactsOf(msg *waE2E.Message) []*waE2E.ContactMessage {
	if c := msg.GetContactMessage(); c != nil {
		return []*waE2E.ContactMessage{c}
	}
	return msg.GetContactsArrayMessage().GetContacts()
}

func small(picture []byte) []byte {
	if len(picture) > thumbLimit {
		return nil
	}
	return picture
}

// detailsOf reads a message's details, and its text with the people it mentions by name.
func (a *account) detailsOf(ctx context.Context, msg *waE2E.Message, text string) (string, details) {
	var d details
	if ci := contextOf(msg); ci != nil {
		text, d.Refs = a.named(ctx, text, ci)
		if ci.GetIsForwarded() || ci.GetForwardingScore() > 0 {
			d.Forwarded = max(ci.GetForwardingScore(), 1)
		}
	}
	if m := msg.GetExtendedTextMessage(); m.GetMatchedText() != "" && (m.GetTitle() != "" || m.GetDescription() != "") {
		d.Cards = []card{{Kind: "link", URL: m.GetMatchedText(), Title: m.GetTitle(), Text: m.GetDescription(), Thumb: small(m.GetJPEGThumbnail())}}
	}
	if p := pollOf(msg); p != nil {
		d.Poll = &poll{Max: p.GetSelectableOptionsCount(), Ends: p.GetEndTime()}
		if d.Poll.Ends > 0 && d.Poll.Ends < 1e12 {
			d.Poll.Ends *= 1000 // seconds
		}
		for _, o := range p.GetOptions() {
			hash := sha256.Sum256([]byte(o.GetOptionName()))
			d.Poll.Options = append(d.Poll.Options, pollOption{ID: pollOptionID(hash[:]), Text: o.GetOptionName()})
		}
	}
	if m := msg.GetLocationMessage(); m != nil {
		d.Place = &place{Lat: m.GetDegreesLatitude(), Lon: m.GetDegreesLongitude(), Address: m.GetAddress(), Live: m.GetIsLive(), Thumb: small(m.GetJPEGThumbnail())}
	} else if m := msg.GetLiveLocationMessage(); m != nil {
		d.Place = &place{Lat: m.GetDegreesLatitude(), Lon: m.GetDegreesLongitude(), Live: true, Thumb: small(m.GetJPEGThumbnail())}
	}
	for _, c := range contactsOf(msg) {
		person := people{Name: c.GetDisplayName(), Phones: vcardPhones(c.GetVcard())}
		if person.Name == "" {
			person.Name = vcardName(c.GetVcard())
		}
		d.People = append(d.People, person)
	}
	return text, d
}

// named writes a text's mentions, which WhatsApp sends as "@<number>", with people's names.
func (a *account) named(ctx context.Context, text string, ci *waE2E.ContextInfo) (string, []ref) {
	var refs []ref
	names := map[string]string{}
	var numbers []ref
	for _, raw := range ci.GetMentionedJID() {
		jid, err := types.ParseJID(raw)
		if err != nil || jid.User == "" {
			continue
		}
		person := a.normalize(ctx, jid, types.EmptyJID)
		name := a.personName(ctx, person, "")
		if a.isMe(person) || a.isMe(jid) {
			if person = a.client.Store.GetJID().ToNonAD(); a.client.Store.PushName != "" {
				name = a.client.Store.PushName
			}
		}
		if name == "" {
			name = jid.User
		}
		names[jid.User] = name
		numbers = append(numbers, ref{Kind: "user", Name: jid.User})
		refs = addRef(refs, ref{Kind: "user", ID: person.String(), Name: name})
	}
	if ci.GetNonJIDMentions() > 0 {
		refs = append(refs, ref{Kind: "everyone", ID: "everyone", Name: "all"})
	}
	return markup(text, numbers, func(r ref) string { return "@" + names[r.Name] }), refs
}

func (a *account) isMe(jid types.JID) bool {
	if a.client == nil || jid.User == "" {
		return false
	}
	return jid.User == a.client.Store.GetJID().User || jid.User == a.client.Store.GetLID().User
}

func (a *account) mentionsMe(refs []ref) bool {
	for _, r := range refs {
		if r.Kind == "everyone" {
			return true
		}
		if jid, err := types.ParseJID(r.ID); r.Kind == "user" && err == nil && a.isMe(jid) {
			return true
		}
	}
	return false
}

// numbered is the opposite of named: the text WhatsApp expects and whom it mentions. Groups that
// address people by LID get LIDs.
func (a *account) numbered(ctx context.Context, chat types.JID, text string, refs []ref) (string, []string) {
	byLID := false
	if chat.Server == types.GroupServer && len(refs) > 0 {
		if info, err := a.client.GetGroupInfo(ctx, chat); err == nil {
			byLID = info.AddressingMode == types.AddressingModeLID
		}
	}
	var jids []string
	text = markup(text, refs, func(r ref) string {
		jid, err := types.ParseJID(r.ID)
		if r.Kind != "user" || err != nil {
			return r.token()
		}
		if byLID && jid.Server == types.DefaultUserServer {
			if lid, _ := a.container.store.GetLIDForPN(ctx, jid); !lid.IsEmpty() {
				jid = lid.ToNonAD()
			}
		}
		if !contains(jids, jid.String()) {
			jids = append(jids, jid.String())
		}
		return "@" + jid.User
	})
	return text, jids
}

// change is a message that only changes another one.
func (m chatMessage) change(target string, d details) chatMessage {
	m.Kind, m.Target, m.Details = "change", target, &d
	return m
}

// historyDetails are what WhatsApp's history says about a message besides the message itself.
func (a *account) historyDetails(ctx context.Context, web *waWeb.WebMessageInfo, msg chatMessage) []chatMessage {
	var out []chatMessage
	if web.GetStarred() {
		out = append(out, msg.change(msg.ID, details{Starred: proto.Bool(true)}))
	}
	if pin := web.GetPinInChat(); pin.GetType() == waWeb.PinInChat_PIN_FOR_ALL {
		at := pin.GetSenderTimestampMS()
		length := pin.GetMessageAddOnContextInfo().GetMessageAddOnDurationInSecs()
		if until := at + int64(length)*1000; length > 0 && until > time.Now().UnixMilli() {
			out = append(out, msg.change(msg.ID, details{Pinned: proto.Bool(true), PinnedUntil: until}))
		}
	}
	for _, update := range web.GetPollUpdates() {
		key := update.GetPollUpdateMessageKey()
		voter := key.GetParticipant()
		if voter == "" {
			voter = key.GetRemoteJID()
		}
		jid, err := types.ParseJID(voter)
		if err != nil && !key.GetFromMe() {
			continue
		}
		who := chatMessage{ID: msg.ID, Chat: msg.Chat, FromMe: key.GetFromMe(), At: update.GetSenderTimestampMS()}
		if !who.FromMe {
			jid = a.normalize(ctx, jid, types.EmptyJID)
			who.Sender, who.SenderName = jid.String(), a.personName(ctx, jid, "")
		}
		out = append(out, who.change(msg.ID, details{Vote: voteOf(update.GetVote())}))
	}
	return out
}

func voteOf(v *waE2E.PollVoteMessage) *vote {
	ids := []string{}
	for _, hash := range v.GetSelectedOptions() {
		ids = append(ids, pollOptionID(hash))
	}
	return &vote{IDs: ids}
}

// ---- vCards ----

// vcardLines gives a vCard's unfolded lines as upper-case property, parameters and value.
func vcardLines(card string) [][3]string {
	card = strings.ReplaceAll(card, "\r\n", "\n")
	card = strings.ReplaceAll(strings.ReplaceAll(card, "\n ", ""), "\n\t", "")
	var out [][3]string
	for _, line := range strings.Split(card, "\n") {
		head, value, ok := strings.Cut(line, ":")
		if !ok {
			continue
		}
		name, params, _ := strings.Cut(head, ";")
		// "item1.TEL" groups a number with its label.
		if _, after, grouped := strings.Cut(name, "."); grouped {
			name = after
		}
		out = append(out, [3]string{strings.ToUpper(strings.TrimSpace(name)), params, strings.TrimSpace(value)})
	}
	return out
}

func vcardName(card string) string {
	for _, line := range vcardLines(card) {
		if line[0] == "FN" {
			return strings.NewReplacer(`\,`, ",", `\;`, ";", `\n`, " ", `\\`, `\`).Replace(line[2])
		}
	}
	return ""
}

// vcardPhones lists the numbers, in WhatsApp's international form where the card has it.
func vcardPhones(card string) []string {
	var out []string
	for _, line := range vcardLines(card) {
		if line[0] != "TEL" {
			continue
		}
		number := line[2]
		for _, param := range strings.Split(line[1], ";") {
			if key, value, _ := strings.Cut(param, "="); strings.EqualFold(key, "waid") && value != "" {
				number = "+" + value
			}
		}
		if number != "" && !contains(out, number) && len(out) < 10 {
			out = append(out, number)
		}
	}
	return out
}

func (p people) vcard() string {
	escape := strings.NewReplacer(`\`, `\\`, ",", `\,`, ";", `\;`, "\r", " ", "\n", " ").Replace
	lines := []string{"BEGIN:VCARD", "VERSION:3.0", "N:;" + escape(p.Name) + ";;;", "FN:" + escape(p.Name)}
	for _, phone := range p.Phones {
		digits := strings.Map(func(r rune) rune {
			if r >= '0' && r <= '9' {
				return r
			}
			return -1
		}, phone)
		if digits != "" {
			lines = append(lines, "TEL;type=CELL;waid="+digits+":+"+digits)
		}
	}
	return strings.Join(append(lines, "END:VCARD"), "\n")
}

// waContent builds the message for what Dar sends without a file: text, a poll, a place or contacts.
func (a *account) waContent(p sendParams, text string, ci *waE2E.ContextInfo) (*waE2E.Message, error) {
	switch d := p.Details; p.Kind {
	case "poll":
		if d.Poll == nil || len(d.Poll.Options) < 2 || len(d.Poll.Options) > 12 {
			return nil, fail("invalidInput", "A poll needs 2 to 12 answers.")
		}
		var options []string
		for _, o := range d.Poll.Options {
			options = append(options, o.Text)
		}
		msg := a.client.BuildPollCreation(text, options, int(d.Poll.Max))
		msg.PollCreationMessage.ContextInfo = ci
		return msg, nil
	case "location":
		if d.Place == nil {
			return nil, fail("invalidInput", "The place is missing.")
		}
		m := &waE2E.LocationMessage{DegreesLatitude: proto.Float64(d.Place.Lat), DegreesLongitude: proto.Float64(d.Place.Lon), JPEGThumbnail: d.Place.Thumb, ContextInfo: ci}
		if text != "" {
			m.Name = proto.String(text)
		}
		if d.Place.Address != "" {
			m.Address = proto.String(d.Place.Address)
		}
		return &waE2E.Message{LocationMessage: m}, nil
	case "contact":
		var cards []*waE2E.ContactMessage
		for _, person := range d.People {
			cards = append(cards, &waE2E.ContactMessage{DisplayName: proto.String(person.Name), Vcard: proto.String(person.vcard())})
		}
		switch len(cards) {
		case 0:
			return nil, fail("invalidInput", "Choose a contact.")
		case 1:
			cards[0].ContextInfo = ci
			return &waE2E.Message{ContactMessage: cards[0]}, nil
		}
		return &waE2E.Message{ContactsArrayMessage: &waE2E.ContactsArrayMessage{DisplayName: proto.String(text), Contacts: cards, ContextInfo: ci}}, nil
	}
	if ci == nil && len(p.Details.Cards) == 0 {
		return &waE2E.Message{Conversation: proto.String(text)}, nil
	}
	m := &waE2E.ExtendedTextMessage{Text: proto.String(text), ContextInfo: ci}
	if len(p.Details.Cards) > 0 {
		c := p.Details.Cards[0]
		m.MatchedText, m.Title, m.Description = proto.String(c.URL), proto.String(c.Title), proto.String(c.Text)
		m.PreviewType, m.JPEGThumbnail = waE2E.ExtendedTextMessage_NONE.Enum(), c.Thumb
	}
	return &waE2E.Message{ExtendedTextMessage: m}, nil
}
