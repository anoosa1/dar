package main

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/disgoorg/godave"
	davesession "github.com/thomas-vilte/dave-go/session"
)

// Watching cameras and screens on Discord. A camera comes over the connection of the call. A
// screen has a voice server of its own: the main gateway is asked to watch (op 20) and answers
// with where it is. Only H.264 is asked for, which every browser decodes, and only from the
// people who are being watched. Dar never sends video.

const (
	rtpPayloadH264 = 103
	rtpPayloadRTX  = 104
	// gapWait is how long a missing packet may still arrive, late or sent again.
	gapWait = 120 * time.Millisecond
	// maxHeld packets wait behind a missing one; maxFrame is the largest picture taken.
	maxHeld  = 512
	maxFrame = 4 << 20
)

// watched is a camera or a screen that is shown.
type watched struct {
	User   string `json:"user"`
	Screen bool   `json:"screen"`
}

// ---- from packets to pictures ----

type videoPacket struct {
	seq    uint16
	ts     uint32
	last   bool // the last packet of a picture
	data   []byte
	padded bool // nothing but padding
}

// videoIn puts the packets of one sender in order and joins them into pictures: H.264 with
// start codes of four bytes, which is how DAVE encrypted them.
type videoIn struct {
	started bool
	next    uint16
	held    map[uint16]videoPacket
	gapAt   time.Time

	frame  []byte
	ts     uint32
	broken bool // a part of this picture is missing
	inUnit bool // in the middle of a unit that is split over packets

	needKey bool // nothing can be shown before the next complete picture
	asked   time.Time
}

func newVideoIn() *videoIn {
	return &videoIn{held: map[uint16]videoPacket{}, needKey: true}
}

// push takes a packet; it returns the pictures that are complete now, and the numbers of
// packets that are missing, once for each gap.
func (v *videoIn) push(p videoPacket, now time.Time) (frames [][]byte, missing []uint16) {
	if !v.started {
		v.started, v.next, v.ts = true, p.seq, p.ts
	}
	switch behind := int16(v.next - p.seq); {
	case behind > 1000: // the sender began anew
		*v = *newVideoIn()
		v.started, v.next, v.ts = true, p.seq, p.ts
	case behind > 0:
		return nil, nil
	}
	v.held[p.seq] = p
	for len(v.held) > 0 {
		if p, ok := v.held[v.next]; ok {
			delete(v.held, v.next)
			v.next++
			v.gapAt = time.Time{}
			if f := v.take(p); f != nil {
				frames = append(frames, f)
			}
			continue
		}
		if v.gapAt.IsZero() {
			v.gapAt = now
			for seq := v.next; len(missing) < 64; seq++ {
				if _, ok := v.held[seq]; ok {
					break
				}
				missing = append(missing, seq)
			}
		}
		if now.Sub(v.gapAt) < gapWait && len(v.held) < maxHeld {
			break
		}
		// Given up: go on with the oldest packet there is.
		oldest := uint16(0x7fff)
		for seq := range v.held {
			oldest = min(oldest, seq-v.next)
		}
		v.next += oldest
		v.gapAt = time.Time{}
		v.frame, v.inUnit, v.broken, v.needKey = v.frame[:0], false, true, true
		v.ts = v.held[v.next].ts
	}
	return frames, missing
}

func (v *videoIn) take(p videoPacket) []byte {
	if p.padded {
		return nil
	}
	if p.ts != v.ts {
		v.ts, v.frame, v.broken, v.inUnit = p.ts, v.frame[:0], false, false
	}
	if !v.broken && !v.unpack(p.data) {
		v.broken, v.needKey = true, true
	}
	if !p.last {
		return nil
	}
	var done []byte
	if !v.broken && !v.inUnit && len(v.frame) > 0 {
		done = append(done, v.frame...)
	}
	v.frame, v.broken, v.inUnit = v.frame[:0], false, false
	return done
}

var startCode = []byte{0, 0, 0, 1}

// unpack adds what a packet carries (RFC 6184): one unit, several, or a part of one.
func (v *videoIn) unpack(data []byte) bool {
	if len(data) < 2 || len(v.frame)+len(data) > maxFrame {
		return false
	}
	switch kind := data[0] & 0x1f; {
	case kind == 24:
		for rest := data[1:]; len(rest) > 0; {
			if len(rest) < 2 {
				return false
			}
			n := int(binary.BigEndian.Uint16(rest))
			if n == 0 || len(rest) < 2+n {
				return false
			}
			v.frame = append(append(v.frame, startCode...), rest[2:2+n]...)
			rest = rest[2+n:]
		}
	case kind == 28:
		if data[1]&0x80 != 0 {
			v.frame = append(append(v.frame, startCode...), data[0]&0xe0|data[1]&0x1f)
			v.inUnit = true
		} else if !v.inUnit {
			return false
		}
		v.frame = append(v.frame, data[2:]...)
		v.inUnit = data[1]&0x40 == 0
	case kind > 0 && kind < 24:
		v.frame = append(append(v.frame, startCode...), data...)
	default:
		return false
	}
	return true
}

// isKeyFrame is whether a picture can be shown without the ones before it.
func isKeyFrame(frame []byte) bool {
	settings, whole := false, false
	for i := 0; i+4 < len(frame); i++ {
		if frame[i] == 0 && frame[i+1] == 0 && frame[i+2] == 0 && frame[i+3] == 1 {
			switch frame[i+4] & 0x1f {
			case 7:
				settings = true
			case 5:
				whole = true
			}
			i += 4
		}
	}
	return settings && whole
}

// ---- on a voice connection ----

// videoFrom handles op 12: who sends video, and under which numbers.
func (v *voiceConn) videoFrom(raw json.RawMessage) {
	type layer struct {
		SSRC    uint32 `json:"ssrc"`
		RTX     uint32 `json:"rtx_ssrc"`
		Quality int    `json:"quality"`
		Active  *bool  `json:"active"`
	}
	var d struct {
		UserID    string  `json:"user_id"`
		AudioSSRC uint32  `json:"audio_ssrc"`
		VideoSSRC uint32  `json:"video_ssrc"`
		Streams   []layer `json:"streams"`
	}
	if json.Unmarshal(raw, &d) != nil || d.UserID == "" {
		return
	}
	best := layer{SSRC: d.VideoSSRC, Quality: -1}
	for _, s := range d.Streams {
		if s.SSRC != 0 && (s.Active == nil || *s.Active) && s.Quality > best.Quality && d.VideoSSRC != 0 {
			best = s
		}
	}
	v.usersMu.Lock()
	if d.AudioSSRC != 0 {
		v.ssrcUsers[d.AudioSSRC] = d.UserID
	}
	for ssrc, user := range v.videoUsers {
		if user == d.UserID && ssrc != best.SSRC {
			v.forgetVideo(ssrc)
		}
	}
	if best.SSRC != 0 {
		v.videoUsers[best.SSRC] = d.UserID
		if best.RTX == 0 {
			best.RTX = best.SSRC + 1
		}
		v.resent[best.RTX] = best.SSRC
	}
	v.usersMu.Unlock()
	v.wantVideo()
}

// forgetVideo drops what is known of a video; usersMu is held.
func (v *voiceConn) forgetVideo(ssrc uint32) {
	delete(v.videoUsers, ssrc)
	delete(v.videos, ssrc)
	for rtx, primary := range v.resent {
		if primary == ssrc {
			delete(v.resent, rtx)
		}
	}
}

// watching is whether someone's video on this connection is being shown.
func (v *voiceConn) watching(user string) bool {
	if v.screenOf != "" {
		return user == v.screenOf
	}
	return v.call.watches(watched{User: user})
}

// wantVideo tells the voice server whose video to send. What is not named, such as audio,
// goes on as it is.
func (v *voiceConn) wantVideo() {
	want := map[string]int{"any": 100}
	v.usersMu.Lock()
	for ssrc, user := range v.videoUsers {
		quality := 0
		if v.watching(user) {
			quality = 100
		} else {
			delete(v.videos, ssrc)
		}
		want[strconv.FormatUint(uint64(ssrc), 10)] = quality
	}
	v.usersMu.Unlock()
	if len(want) > 1 {
		_ = v.sendJSON(15, want)
	}
}

// restartVideo makes a sender begin with a complete picture, for a screen that lost its place.
func (v *voiceConn) restartVideo(user string) {
	v.usersMu.Lock()
	defer v.usersMu.Unlock()
	for ssrc, sender := range v.videoUsers {
		if sender == user && v.videos[ssrc] != nil {
			v.videos[ssrc].needKey = true
		}
	}
}

// video takes one decrypted packet of a camera or a screen.
func (v *voiceConn) video(ssrc uint32, resent bool, p videoPacket) {
	now := time.Now()
	v.usersMu.Lock()
	defer v.usersMu.Unlock()
	if resent {
		primary, ok := v.resent[ssrc]
		if !ok || len(p.data) < 2 {
			return
		}
		ssrc, p.seq, p.data = primary, binary.BigEndian.Uint16(p.data), p.data[2:]
		p.padded = len(p.data) == 0
	}
	user := v.videoUsers[ssrc]
	if user == "" || !v.watching(user) {
		return
	}
	in := v.videos[ssrc]
	if in == nil {
		in = newVideoIn()
		v.videos[ssrc] = in
	}
	p.data = append([]byte(nil), p.data...)
	frames, missing := in.push(p, now)
	if len(missing) > 0 {
		v.askAgain(ssrc, missing)
	}
	for _, f := range frames {
		out := make([]byte, v.dave.MaxDecryptedFrameSize(godave.UserID(user), len(f)))
		n, err := v.dave.Decrypt(godave.UserID(user), f, out)
		if err != nil || n == 0 {
			in.needKey = true
			continue
		}
		key := isKeyFrame(out[:n])
		if in.needKey && !key {
			continue
		}
		in.needKey = false
		v.call.a.emit("voiceVideo", map[string]any{"user": user, "screen": v.screenOf != "", "key": key, "data": out[:n]})
	}
	if in.needKey && now.Sub(in.asked) > time.Second {
		in.asked = now
		v.feedback(206, 1, ssrc, nil)
	}
}

// askAgain asks for packets that did not arrive (a generic NACK).
func (v *voiceConn) askAgain(ssrc uint32, missing []uint16) {
	var body []byte
	for i := 0; i < len(missing); {
		first := missing[i]
		var others uint16
		for i++; i < len(missing) && missing[i]-first <= 16; i++ {
			others |= 1 << (missing[i] - first - 1)
		}
		body = binary.BigEndian.AppendUint16(body, first)
		body = binary.BigEndian.AppendUint16(body, others)
	}
	v.feedback(205, 1, ssrc, body)
}

// feedback sends an RTCP message about someone's video. Its first eight bytes stay readable.
func (v *voiceConn) feedback(kind, format byte, ssrc uint32, body []byte) {
	packet := []byte{0x80 | format, kind}
	packet = binary.BigEndian.AppendUint16(packet, uint16(2+len(body)/4))
	packet = binary.BigEndian.AppendUint32(packet, v.ssrc)
	secret := append(binary.BigEndian.AppendUint32(nil, ssrc), body...)
	nonce := make([]byte, v.aead.NonceSize())
	binary.BigEndian.PutUint32(nonce, v.nonce.Add(1))
	out := v.aead.Seal(packet, nonce, secret, packet[:8:8])
	_, _ = v.udp.Write(append(out, nonce[:4]...))
}

// ---- what is watched in a call ----

func (c *dcCall) watches(w watched) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return slices.Contains(c.watched, w)
}

// show begins or stops showing someone's camera or screen. Asking again for what is shown
// already sends a complete picture.
func (c *dcCall) show(ctx context.Context, w watched, on bool) error {
	c.mu.Lock()
	had := slices.Contains(c.watched, w)
	if on == had {
		conn := c.conn
		if w.Screen {
			conn = c.screens[w.User].connection()
		}
		c.mu.Unlock()
		if on && conn != nil {
			conn.restartVideo(w.User)
		}
		return nil
	}
	if on && len(c.watched) >= 4 {
		c.mu.Unlock()
		return fail("conflict", "Four at a time is the most that can be watched.")
	}
	if on {
		c.watched = append(c.watched, w)
	}
	conn := c.conn
	c.mu.Unlock()
	if !on {
		c.unwatch(w, true)
		return nil
	}
	if !w.Screen {
		if conn != nil {
			conn.wantVideo()
		}
		c.report()
		return nil
	}
	c.mu.Lock()
	if c.screens == nil {
		c.screens = map[string]*dcScreen{}
	}
	screen := &dcScreen{key: c.streamKey(w.User)}
	c.screens[w.User] = screen
	c.mu.Unlock()
	c.report()
	if err := c.askStream(ctx, 20, screen.key); err != nil {
		c.unwatch(w, false)
		return err
	}
	return nil
}

// unwatch stops showing something; tell says so to Discord, which may have ended it itself.
func (c *dcCall) unwatch(w watched, tell bool) {
	c.mu.Lock()
	gone := slices.Contains(c.watched, w)
	c.watched = slices.DeleteFunc(slices.Clone(c.watched), func(other watched) bool { return other == w })
	conn := c.conn
	var screen *dcScreen
	if w.Screen {
		screen = c.screens[w.User]
		delete(c.screens, w.User)
	}
	c.mu.Unlock()
	if !gone {
		return
	}
	screen.close()
	if screen != nil && tell {
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		_ = c.askStream(ctx, 19, screen.key)
		cancel()
	}
	if !w.Screen && conn != nil {
		conn.wantVideo()
	}
	c.report()
}

// follow stops showing someone who left, or turned off the camera or the screen.
func (c *dcCall) follow(vs dcVoiceState) {
	c.mu.Lock()
	away := deref(vs.ChannelID) != c.channelID
	c.mu.Unlock()
	for w, on := range map[watched]bool{{User: vs.UserID}: vs.SelfVideo, {User: vs.UserID, Screen: true}: vs.SelfStream} {
		if away || !on {
			c.unwatch(w, true)
		}
	}
}

// unwatchAll stops everything that is shown, such as when the call ends or connects anew.
func (c *dcCall) unwatchAll(screensOnly bool) {
	c.mu.Lock()
	all := slices.Clone(c.watched)
	c.mu.Unlock()
	for _, w := range all {
		if w.Screen || !screensOnly {
			c.unwatch(w, false)
		}
	}
}

// ---- shared screens ----

// dcScreen is a screen that is watched, with its own voice connection.
type dcScreen struct {
	key             string
	server, channel string
	token, endpoint string
	conn            *voiceConn
	cancel          context.CancelFunc
}

func (s *dcScreen) connection() *voiceConn {
	if s == nil {
		return nil
	}
	return s.conn
}

func (s *dcScreen) close() {
	if s == nil || s.conn == nil {
		return
	}
	s.cancel()
	s.conn.close()
}

// streamKey names someone's screen to Discord; mu is held.
func (c *dcCall) streamKey(user string) string {
	if c.guildID == "" {
		return "call:" + c.channelID + ":" + user
	}
	return "guild:" + c.guildID + ":" + c.channelID + ":" + user
}

func (c *dcCall) askStream(ctx context.Context, op int, key string) error {
	gw := c.a.gw.Load()
	if gw == nil {
		return fail("notConnected", "Discord is not connected.")
	}
	return gw.send(ctx, op, map[string]any{"stream_key": key})
}

// streamEvent handles what Discord says about the screens that are watched.
func (a *dcAccount) streamEvent(event string, raw json.RawMessage) {
	var d struct {
		Key      string  `json:"stream_key"`
		Server   string  `json:"rtc_server_id"`
		Channel  string  `json:"rtc_channel_id"`
		Token    string  `json:"token"`
		Endpoint *string `json:"endpoint"`
		Reason   string  `json:"reason"`
	}
	if json.Unmarshal(raw, &d) != nil {
		return
	}
	a.mu.Lock()
	c, me := a.call, a.me.ID
	a.mu.Unlock()
	if c == nil {
		return
	}
	user := d.Key[strings.LastIndexByte(d.Key, ':')+1:]
	c.mu.Lock()
	screen := c.screens[user]
	if screen == nil || screen.key != d.Key {
		c.mu.Unlock()
		return
	}
	switch event {
	case "STREAM_CREATE":
		screen.server, screen.channel = d.Server, d.Channel
	case "STREAM_SERVER_UPDATE":
		screen.token, screen.endpoint = d.Token, deref(d.Endpoint)
	case "STREAM_DELETE":
		c.mu.Unlock()
		c.unwatch(watched{User: user, Screen: true}, false)
		if text := streamEnded[d.Reason]; text != "" {
			a.emit("voiceNotice", map[string]any{"text": text})
		}
		return
	}
	if screen.server == "" || screen.token == "" || screen.endpoint == "" || c.ended {
		c.mu.Unlock()
		return
	}
	old := *screen
	ctx, cancel := context.WithCancel(c.ctx)
	channel := screen.channel
	if channel == "" {
		channel = c.channelID
	}
	conn := newVoiceConn(c, me, screen.server, channel, c.sessionID, screen.token, screen.endpoint)
	conn.screenOf = user
	conn.dave.SetChannelID(streamGroup(screen.server))
	screen.conn, screen.cancel = conn, cancel
	c.mu.Unlock()
	old.close()
	go c.runScreen(ctx, screen, conn, user)
}

var streamEnded = map[string]string{
	"stream_full":  "This screen has as many viewers as Discord allows.",
	"unauthorized": "You are not allowed to watch this screen.",
}

// streamGroup is the DAVE group of a shared screen: one less than its server.
func streamGroup(server string) godave.ChannelID {
	id, err := strconv.ParseUint(server, 10, 64)
	if err != nil || id == 0 {
		return 0
	}
	return godave.ChannelID(id - 1)
}

// runScreen runs the connection of a screen until it ends.
func (c *dcCall) runScreen(ctx context.Context, screen *dcScreen, conn *voiceConn, user string) {
	code, err := conn.run(ctx)
	conn.close()
	if ctx.Err() != nil {
		return
	}
	c.mu.Lock()
	current := c.screens[user] == screen && screen.conn == conn
	c.mu.Unlock()
	if current {
		c.a.bridge.log.Warnf("Discord screen for %s closed with %d: %v", c.a.id[:8], code, err)
		c.unwatch(watched{User: user, Screen: true}, true)
	}
}

func newVoiceConn(c *dcCall, me, server, channel, session, token, endpoint string) *voiceConn {
	conn := &voiceConn{call: c, userID: me, guildID: server, channelID: channel, sessionID: session, token: token,
		endpoint: endpoint, scheme: c.a.bridge.discordURLs.voiceScheme, ssrcUsers: map[uint32]string{},
		videoUsers: map[uint32]string{}, resent: map[uint32]uint32{}, videos: map[uint32]*videoIn{}}
	conn.dave = davesession.New(godave.UserID(me), conn, davesession.WithLogger(daveLog))
	return conn
}

type watchParams struct {
	Account string `json:"account"`
	User    string `json:"user"`
	Screen  bool   `json:"screen"`
	On      bool   `json:"on"`
}

func (b *bridge) dcVoiceWatch(ctx context.Context, raw json.RawMessage) (any, error) {
	p, err := decode[watchParams](raw)
	if err != nil {
		return nil, err
	}
	a, err := b.discordRunning(p.Account)
	if err != nil {
		return nil, err
	}
	if !validSnowflake(p.User) {
		return nil, fail("invalidInput", "Unknown person.")
	}
	a.mu.Lock()
	call := a.call
	a.mu.Unlock()
	if call == nil {
		return nil, fail("conflict", "You are not in a call.")
	}
	return map[string]any{}, call.show(ctx, watched{User: p.User, Screen: p.Screen}, p.On)
}
