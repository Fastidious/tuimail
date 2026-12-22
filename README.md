# tuimail

A calm, beautiful terminal email client, written in Rust with ratatui.

![tuimail in its Lantern look: folders on the left, messages top right, and the one being read below](docs/lantern.png)

tuimail reads and sends mail with Gmail, iCloud, Outlook.com and any
IMAP/SMTP server, with all your accounts in one inbox. Mail stays on the
server, so your other apps keep working; tuimail keeps a local cache, so
reading, threads and full-text search are instant and work offline. Every
key is a Ctrl combination, there are no modes, and Ctrl+Z undoes anything,
sending included. HTML mail is laid out for the terminal with its pictures,
calendar invitations say what and when, and OpenPGP and a spellchecker are
built in. With no accounts set up it opens a demo mailbox to try it on.

<table>
<tr>
<td><img src="docs/threads.png" alt="Threaded conversations in Tokyo Night"></td>
<td><img src="docs/compose.png" alt="Replying in the compose window, over the mail"></td>
</tr>
<tr>
<td><img src="docs/invite.png" alt="A calendar invitation in Catppuccin Mocha: what, when in your time, where and who"></td>
<td><img src="docs/pgp.png" alt="An encrypted, signed message, opened"></td>
</tr>
</table>

## Install

tuimail runs on macOS and Linux, in any terminal. With Rust 1.88 or later:

```sh
cargo install --path .                     # puts tuimail in ~/.cargo/bin
install -Dm644 doc/tuimail.1 ~/.local/share/man/man1/tuimail.1   # man tuimail
```

On macOS, if you rebuild often, use `scripts/install.sh` instead. It builds
tuimail, signs it with your Apple Development certificate and puts it in
`~/.local/bin`. Without a certificate's signature, every build is a new
program to the keychain, and it asks for your password again even after
**Always Allow**.

Or run it from the source without installing:

```sh
cargo run --release
cargo run --release -- --theme catppuccin-mocha --icons nerd --threaded
```

| Flag | Values |
| --- | --- |
| `--theme` | `lantern` (default), `paper`, `mono`, `catppuccin-mocha`, `catppuccin-latte`, `tokyo-night` |
| `--icons` | `unicode` (default), `nerd`, `ascii`; or set `TUIMAIL_ICONS` |
| `--color` | `truecolor`, `256`, `16`; detected automatically if left out |
| `--threaded` | start in threaded view |
| `--demo` | open the demo mailbox even with accounts set up |
| `--no-config` | ignore the config file (and so open the demo mailbox) |
| `--log FILE` | write what tuimail does to FILE, for a bug report (no mail in it) |

## Accounts

**Ctrl+K › Add account…** asks for your name, your address and an app
password. It checks that it can both read and send with them, keeps the
password in the system keychain (macOS Keychain, or the Secret Service on
Linux: GNOME Keyring, KWallet) and adds the account to your config file.
Gmail and iCloud need an app password, made in your account's security
settings; the window says where. For an address on a domain of its own,
tuimail looks the domain up: if iCloud, Gmail (Google Workspace) or
Outlook.com has its mail, that's picked for you, and otherwise the servers
the domain publishes are filled in (from its DNS, or its autoconfig file over
HTTPS). Only the domain is sent, never your address, and nothing found is
connected to until you press Enter, so check it first. **← →** on the service
changes it. For iCloud with
your own domain, the username is your @icloud.com address, which is the one
Apple signs you in with. For a server that wasn't found, give the IMAP server's name.
The SMTP server is guessed from it (imap.example.com → smtp.example.com)
unless you give one.

**Outlook.com** (and Hotmail, Live, MSN) has no password to type: Enter
opens Microsoft's sign-in page in your browser. Pick your account and allow
access; the browser then ends on a page that can't be reached, which is
expected. Copy that page's whole address and paste it into tuimail. Only a
renewable token is kept, in the keychain, and it's refreshed as needed. If
Microsoft asks you to sign in again, the status line says so: **Ctrl+K ›
Sign in again** does it. tuimail signs in as Thunderbird does, with
Thunderbird's registration; give `client_id` in the account to use your own
app registration, which listens for the browser on `http://localhost`
instead of asking you to paste.

Connections are always encrypted. For reading, port 993 is TLS from the
start and `host:143` upgrades with STARTTLS. For sending, port 465 is TLS
from the start and any other port (such as 587) must offer STARTTLS, or
tuimail won't send your password. Running Add account again for an account
you have replaces its password.

**Ctrl+K › Account settings…** changes an account's name, how you appear in
From, its [aliases](#aliases) and its signature. **Ctrl+K › Remove this account…** takes it out of
the config, the keychain and the cache. Nothing on the server is touched,
and anything of it waiting in the Outbox has to go or be discarded first.

You can also write accounts in the config yourself:

```toml
[[account]]
address = "you@gmail.com"          # Gmail and iCloud need nothing else

[[account]]
name = "Work"
from_name = "Your Name"             # how people see you in the From line
address = "you@example.com"
imap = "imap.example.com"           # or "imap.example.com:143"
smtp = "smtp.example.com:587"       # 465 if left out
smtp_security = "starttls"          # or "tls"; only for unusual ports
username = "you"                    # if it isn't the address
password_command = "pass show mail/work"   # instead of the keychain

[[account]]
address = "you@your-domain.com"     # iCloud with your own domain
provider = "icloud"
username = "you@icloud.com"

[[account]]
address = "you@outlook.com"         # signs in with Microsoft in the browser
```

### Aliases

Other addresses whose mail comes to the same account go in **Aliases** in
Account settings, with commas between. Below them, **← →** on **Address**
picks the account's own address or an alias, and **Your name** and
**Signature** are that one's; an alias that leaves them empty uses the
account's. In the config they look like this:

```toml
[[account]]
address = "you@example.com"
aliases = ["sales@example.com", "Ann Other <ann@example.com>"]

[signatures]
"sales@example.com" = "The sales desk"   # left out, the account's; "", none at all
```

A message's header has the name you gave the address it came to: "to Ann
Other". **Ctrl+H** shows the address itself, among all the headers. A reply goes
out from that address, with that address's signature, and **Reply all** leaves
every address of yours out. **← →** on From goes through them all. Your provider has to let you send from an alias:
Gmail puts your own address back in unless it's set up there under "Send mail
as", and a server that refuses leaves the message in the Outbox with its
reason. An alias has a PGP key of its own, if you make or import one.

### How sending works

Send puts the message in the **Outbox**, where it waits ten seconds
(`send_delay`, 0 to 60) so **Ctrl+Z** can take it back to the compose window;
the status line counts down. Then it goes to your SMTP server. Bcc
recipients get it without a Bcc line; your copy in Sent keeps it. If any
recipient is refused, nobody gets it, and it waits in the Outbox with the
server's reason: **Enter** opens it to fix, **Ctrl+D** keeps it as a draft
instead. Network trouble is retried by itself with growing gaps, and **F5**
tries again now.

Once the server has the message, tuimail marks what you answered as
replied, removes the draft it was written as, and puts a copy in Sent.
Gmail and Outlook.com file that copy themselves, and for other servers
tuimail looks before adding one, so there are no duplicates. Quitting sends
whatever is still waiting. Anything that can't go yet stays in the outbox
(`~/Library/Application Support/tuimail/outbox` on macOS,
`~/.local/share/tuimail/outbox` on Linux), not in the cache, and goes the
next time you open tuimail.

### How sync works

The server stays the source of truth, so your other mail apps keep working
alongside tuimail. Every change you make (read, star, archive, move, label,
delete) goes to the server straight away; deleting from Trash waits eight
seconds so **Ctrl+Z** can still take it back. The same change to many
messages goes as one, a message you open is fetched ahead of whatever is
waiting, and changes that haven't gone when you quit, or while you're
offline, are kept and go next time. Headers for all your mail are
cached, and the text of the last twelve months, so search finds words in
bodies too; older messages and attachments are fetched when you open them.
New mail arrives through IMAP IDLE, other folders, and which folders and
labels there are, are checked every five minutes, and **F5** checks
everything now. Gmail is synced through All Mail
with its labels, so a message with three labels is stored once.

The cache is a SQLite file in `~/Library/Caches/tuimail` on macOS and
`~/.cache/tuimail` (or `$XDG_CACHE_HOME/tuimail`) on Linux. Deleting it is
safe: tuimail fetches everything again. Only changes that hadn't reached the
server yet are lost with it.

When a server can't be reached, its account says "offline" in the folders,
and the status line says why and when it was last up to date; tuimail
tries again with growing gaps, and **F5** tries now. After the computer
sleeps, every account checks its connection at once and makes a new one if
it died, rather than waiting to find out. Opening tuimail with 100,000
messages takes about a fifth of a second.

## Reading

The header above a message is the same height for every message, so the
text always starts in the same place as you move down the list. It shows
who and when, the subject, who it went to with its labels, and one row for
the rest: PGP, attachments, mailing list, pictures, HTML. What doesn't fit
becomes **+N more**; click it, or press **Ctrl+B**, for the full header with
every recipient, label and attachment (Ctrl+B again goes back).

**Ctrl+H** opens every header the message was sent with (Received,
Authentication-Results, DKIM-Signature and the rest), in order and as they
came, in a window that scrolls with **↑ ↓**, **PgUp PgDn**, **Space** or the
wheel; **Esc** closes it. tuimail keeps only the headers it needs, so these
are fetched from the server when you ask, which doesn't mark the message
read.

Plain text is shown when a message has it, and text sent as `format=flowed`
(Thunderbird does) is joined up so it wraps to the pane instead of breaking
at 72 columns. HTML-only mail is laid out for the terminal: headings, lists, quotes, tables and links. Layout tables are
unfolded, hidden text stays hidden, and tracking pixels and spacers are left
out. **Ctrl+V** switches between text and HTML for all the mail that has
both, and is remembered (`prefer_html` in the config); mail with only one
of them shows what it has. **Ctrl+W** opens the HTML in your browser, with
nothing in it allowed to load.

Pictures that come with the message are drawn in it: with the kitty graphics
protocol (kitty, Ghostty, WezTerm), iTerm2's, or Sixel, and as coloured
blocks anywhere else. `images` picks one, or `off`. Pictures from the web
never load by themselves, because loading them tells the sender you read
it; **Ctrl+K › Load pictures from the web** fetches them for one message,
and `remote_images = "never"` turns that off too.

Click an attachment to open it in its app, or use **Ctrl+K › Save to
Downloads**. Files that could run code (scripts, apps, installers) are
saved, never opened.

Long quotes fold to their first lines; **Enter** (or a click on the fold)
shows the rest. A calendar invitation shows what it is, when in your own
time zone, where, who sent it and how often it repeats; "add to calendar"
opens the invitation in your calendar app. A huge plain-text message (a log,
a digest) shows its first 512 KB here, and **Ctrl+K › Open the text in
another app** has all of it.

Mail from a mailing list says so under the header. **unsubscribe** (or
**Ctrl+K › Unsubscribe from this list…**) says how it will happen and asks
first. A list that offers one-click unsubscribing (RFC 8058) is told so
directly; one that only has a web page has it opened; one that wants an
email gets one written for you to send. Nothing is ever sent by itself.

### Waiting for an answer

**Waiting**, under Flagged in the folders, has the conversations of the last
thirty days where you wrote last and nobody has answered. One leaves as soon
as somebody does, and **Ctrl+K › Stop waiting for an answer** takes it out
yourself (**Ctrl+Z** puts it back); write again, and it's a new wait. Mail to
yourself, to mailing lists and to addresses nobody reads (`noreply@` and the
like) doesn't count, and a message that bounced is still waiting. It's worked
out from the mail that's here, whichever app you sent it from.

### Folders and labels

**Ctrl+K › New folder…** makes one in the account you're in (a label, in
Gmail); `Work/Clients` makes Clients inside Work. **Rename this folder…** and
**Delete this folder…** are there when one of your own is open. Deleting a
folder moves its mail to the Trash first, and the folder goes only once the
server says it's empty; a Gmail label's mail stays in All Mail. Folders with
others inside them, and the ones every account has, can't be deleted.

**Ctrl+K › Mute or unmute this folder** quiets the one that's open, whichever
it is: no unread count and no brighter name for new mail, with a mute sign
where the count was. Its mail isn't counted in All Inboxes, Unread or Flagged
either, and a muted Inbox doesn't announce what comes in. Mail in an Inbox
counts there whatever its labels, so a muted label quiets what skips the
Inbox. It's tuimail's own setting: nothing changes on the server.

**Empty Trash…** and **Empty Spam…** delete for good. They ask first, with the
server's count of the messages, and delete those and no others: what comes in
meanwhile stays. All of these but muting need the account to be connected.

### Many at once

**Shift+↑ ↓** (or Shift+click) picks a run of messages, **Ctrl+click** picks
one more, and **Ctrl+A** picks everything in the list. Star, read, archive,
delete, move and label then apply to all of them, and **Esc** lets go.
**Ctrl+K › Mark all as read here** does what it says, and **Move to Spam**
or **Not spam** teaches the server along with moving the mail.

## PGP

OpenPGP is built in; nothing else needs installing. **Ctrl+K › Make a PGP
key** makes one for the account you're in (Ed25519, with an X25519 key for
encryption). Its secret half is kept in the system keychain, and its public
half in tuimail's data folder (`~/Library/Application Support/tuimail/keys`
or `~/.local/share/tuimail/keys`) with the keys of the people you write to.

- **Reading.** Encrypted mail opens as you read it, and a line under the
  header says what it was: "Encrypted · signed by Ada ✓", a signature that
  doesn't match, or one from a key you don't have. PGP/MIME (RFC 3156) and
  inline PGP both work, and so do the encrypted subject lines of Thunderbird
  and others. What it said stays in memory: never in the cache, never in the
  search index. Files from inside open from a folder only you can read.
- **Writing.** **Ctrl+L** in the compose window encrypts (and signs) to
  everyone and to you; the PGP line says who has a key and who doesn't.
  The subject is encrypted too, and Bcc recipients aren't named to the
  others. **Ctrl+G** signs without encrypting, and again takes it off. A reply
  to encrypted mail is encrypted when everyone has a key. Drafts of
  encrypted mail are stored on the server encrypted to you alone.
- **Keys.** People's keys arrive by themselves in their mail's Autocrypt
  headers, and yours goes out in yours (`autocrypt = false` stops that).
  While writing, **Ctrl+X › Look up keys** asks the recipients' own domains
  (WKD), then keys.openpgp.org. **Import a PGP key…** takes a key file, yours or
  someone's, and a key attached to a message is added when you open it.
  **Export my PGP key** writes your public key to Downloads to share, and
  **Back up my PGP key…** writes your secret key locked with a passphrase.
  **PGP keys…** lists yours and everyone else's, with where each came from
  and when it was last seen; **⌫** removes one (yours asks first, as mail
  encrypted to it can't be read without it).
- **Several keys of yours.** Importing another for the same address adds it
  beside the ones you have, and they all open mail. One is in use: it signs,
  your own copies are encrypted to it, and it's the one that goes out with
  your mail. In **PGP keys…**, **Enter** puts another in use and **Ctrl+S**
  backs up the one selected.

## Configuration

`~/.config/tuimail/config.toml`, or `$XDG_CONFIG_HOME/tuimail/config.toml`.
Every setting is optional, and flags win over the file.

tuimail opens the way you left it. A theme picked with **F2** or the
palette, an icon set (**F3**), a colour depth (**F4**), threads (**Ctrl+T**),
the full header (**Ctrl+B**), the folders shown or hidden (**Ctrl+O**),
the message or the compose window maximised (**F6**),
text or HTML for the mail you read (**Ctrl+V**) and write (**Ctrl+K**),
spelling checked or not, muted folders, and the panes' sizes, dragged with the mouse, are written into the config file
as soon as you choose them. Only those lines change; the rest of the
file, comments and accounts included, stays as it was. A flag given for one
run (`--theme mono`) isn't written, nor is the colour depth found out from
your terminal, and `--no-config` writes nothing. See
[`examples/config.toml`](examples/config.toml) for all of them: theme, icons,
colour depth, threaded view, where replies go (above or below the quote),
HTML and pictures, Autocrypt, notifications, spelling and its languages, a
signature per address, and new keys for any action. If something in the file is wrong, tuimail says
what and starts anyway. `man tuimail` (from `doc/tuimail.1`) has the short
version of all of this.

### Notifications

New mail in the Inbox says so on your desktop, through the terminal (OSC 9,
or 777 and 99 where the terminal wants those), when you aren't looking at
tuimail: never for mail you sent, mail you've read, or mail older than two
days arriving late, and never for a [muted](#folders-and-labels) Inbox. `notifications = "private"` says only that mail came,
and `"off"` says nothing. An encrypted message never shows its subject.
Inside tmux, let it through with `set -g allow-passthrough on`.

### Terminals

tuimail works in any terminal on macOS and Linux, at any size down to
40×10, with 24-bit colour, 256 or 16. `icons = "nerd"` uses Nerd Font
symbols; on the Linux console it keeps to plain ASCII by itself. Right-to-left
and wide text (Arabic, Hebrew, Chinese, emoji) keep the columns straight.
Every colour was checked for contrast (WCAG 4.5:1 for text, 3:1 for the
quieter marks) in all six looks.

### When something goes wrong

`tuimail --log FILE` writes what it does (connections, syncs, what each
server answered) without any mail, name, address or password in it, so it
can be shared in a bug report. When a server describes a message in a way
that breaks the standard, tuimail mends what it can and carries on, and the
log notes the shape of what was wrong, without its words. If tuimail meets a
bug, it puts the terminal
back as it was and writes a short report in `crashes/` in its data folder
(`~/Library/Application Support/tuimail` or `~/.local/share/tuimail`),
again with no mail in it. A bug in one account's sync stops only that
account: the status line says so, and **F5** starts it again.

## Keys

Everything uses Ctrl, so there are no modes. **Ctrl+K** opens the command
palette, where you can run any action, jump to any folder, switch theme,
open a link or attachment, or search all mail. Actions are grouped by what
they're for; type and the best matches come first. An action that switches
something says what's in effect now, beside its key: the theme, flat or
threaded, text or HTML. While writing, **Ctrl+K** cuts and **Ctrl+X** opens
the palette, with what applies to the draft.
**F1** lists every key, taken from your own bindings, and **Ctrl+K › About**
says which version this is.

- **↑ ↓ PgUp PgDn** move · **Tab** next pane · **Enter** opens (a draft opens for editing)
- **Type** to filter the list · **Esc** clears the filter or goes back
- **Ctrl+N** new · **Ctrl+R** reply · **Ctrl+Shift+R** / **Alt+R** reply all · **Ctrl+F** forward
- **Ctrl+E** archive · **Ctrl+D** delete · **Ctrl+G** move · **Ctrl+L** labels · **Ctrl+S** star · **Ctrl+U** read or unread
- **Ctrl+Z** undoes the last action, including a send
- **Ctrl+V** text or HTML · **Ctrl+W** HTML in the browser · **Ctrl+B** full header or short · **Ctrl+H** all headers
- **Ctrl+T** flat or threaded · **Ctrl+O** shows or hides the folders · **Ctrl+Q** quits
- **F5** checks for new mail
- **F6** (or **Alt+M**) maximises the message, and back again: the folders
  shrink to a rail of dots and the list to a few rows around the message
  you're on. While writing, it does the same for the compose window
- **F2** next theme · **F3** icon set · **F4** colour depth
- **F7** next misspelt word, while writing
- **Shift+↑ ↓** picks several · **Ctrl+A** picks them all
- **Alt+A** puts a cursor in the message to select text with; see [Copying text](#copying-text)

In threaded view, actions apply to the whole conversation, except that
deleting a draft discards that draft alone, and deleting a conversation
leaves its drafts. Actions without
a key of their own (account settings, unsubscribe, spam, PGP keys and
others) are listed at the end of **F1** and found by name in **Ctrl+K**;
any of them can be given a key in `[keys]`.

### Copying text

Drag over a message to select text: it's copied when you let go, ready to
paste in any app. Two clicks take a word, so a code or an address comes out
whole and without the brackets or full stop around it, and three take the
paragraph. Dragging past the edge scrolls. The header can be selected too.

By keys, **Alt+A** puts a cursor in the message. Go to where you want to start
and press **Enter**, go to the end and press **Enter** again to copy.
**Shift** and the arrows select straight away, **Ctrl+A** takes the whole
text, **Alt+A** and **Alt+6** work as they do while writing, and **Esc**
stops. *Select text* is in **Ctrl+K** as well.

Text is copied as it was written: lines that were only broken to fit your
window are put back together, and quote bars and rules are left out. Quotes
that are folded away are copied as […].

Copied text goes to the system's clipboard, with `pbcopy` on a Mac and
`wl-copy`, `xclip` or `xsel` on Linux, whichever is installed. Over SSH, or
with none of those, tuimail asks your terminal to do it (OSC 52), through tmux
if you're in one. Ghostty, kitty, WezTerm, foot and iTerm2 can, though some
have to be allowed to; Apple's Terminal can't.

### Writing

The compose window opens over your mail. **Tab** moves between fields (it
skips empty Cc and Bcc; **↓** reaches them). On From, **← →** changes the
account or alias and swaps its signature in. A reply goes where the message
asks for it (Reply-To), or else to its sender.

- **Ctrl+Y** sends (so does **Ctrl+Enter**, where the terminal passes it on
  as itself). It asks first if there's no subject,
  or if you mention an attachment and nothing is attached.
- You write plain text. Your message goes out as that text, with an HTML
  part made from its Markdown beside it, so `**bold**` is bold for people
  whose mail app shows HTML; **Ctrl+P** previews it. HTML typed into the
  text (or in a message you quote) stays text, and pictures become links,
  so nothing loads when it's read. **Ctrl+W** on a sent message opens that
  HTML.
- The plain text goes out as `format=flowed`, with long lines broken near
  72 columns: plain-text readers and mailing lists get tidy lines, and mail
  apps that know the format join them up again and wrap to their own width.
  Code, tables and links are never broken.
- **Ctrl+T** sends this message as plain text only, with no HTML part (and
  again to put it back); the window's bottom edge says which it will be. A
  reply to plain-text mail starts as plain text only, and a reply to HTML
  mail with both. `send_html = false`, or **Ctrl+K › New mail: plain text
  only, or with HTML**, makes plain text only the start for everything. A
  draft reopens as it was saved.
- Forwarding keeps the original's attachments, fetched from the server
  while you write.
- **Ctrl+O** attaches a file · **Ctrl+S** saves a draft (drafts also save
  themselves while you type) · **Esc** closes and keeps the draft. A reply
  or forward you wrote nothing in isn't kept.
- **Ctrl+L** encrypts with PGP, and **Ctrl+G** signs without encrypting; see
  [PGP](#pgp).
- **Ctrl+X** opens the command palette: everything the draft can do, your PGP
  keys, and the looks.
- **Alt+A** starts selecting, in the text or any field: the arrows and every
  other key that moves extend it, and **Esc** or **Alt+A** again drops it.
  Dragging with the mouse selects as well, and so do **Shift** and the arrows
  where the terminal passes them on. Typing takes the place of what's
  selected.
- **Ctrl+K** cuts what's selected, or else from the cursor to the end of the
  line; pressed again, it adds to what it cut. **Alt+6** copies, and
  **Ctrl+U** pastes what was last cut or copied in tuimail, in this message or
  another. What you select and then cut or copy goes to the system's clipboard
  too; cutting to the end of a line leaves that alone. Your terminal's own
  paste brings in text from other apps.
- **Ctrl+J** re-wraps the paragraph the cursor is in, or every one in what's
  selected, as in nano: a quote's broken lines are put together and broken
  again to fit, with the `>` marks on each. Then it goes on to the next, so
  pressing it again works down a quote. Text that isn't quoted, as in a
  forwarded message, becomes one line that wraps by itself. Lists, code,
  tables, headings and signatures stay as they are, but for `> >` becoming
  `>>`.
- **Ctrl+A** and **Ctrl+E** go to the start and end of the line, and
  **Ctrl+W** deletes the word before the cursor. **Ctrl+Z** in the text takes
  any change back.
- If Alt types accented letters, as on a Mac where Option isn't set to be
  Meta, *Select text* and *Copy what's selected* are in **Ctrl+X**, or give
  them other keys (`select_text` and `copy_text` in `[keys]`).
- Recipients complete from people you've written to or heard from, and then
  from your own addresses.
- **F7** goes to the next misspelt word; see [Spelling](#spelling).
- **F6** (or **Alt+M**) makes the window nearly as big as the terminal, and
  back again. Reading and writing each keep their own size.

### Spelling

Misspelt words in the subject and the text are underlined as you write, once
you've left them. **F7** goes to the next one and opens a list under it: what
you may have meant, **Add to dictionary**, and **Ignore in this message**.
**↑ ↓** and **Enter** choose, **F7** again goes on to the next, and **Esc**
closes the list. Clicking an underlined word opens it too, and **Ctrl+Z** in
the text takes a correction back. It never holds up sending.

Only your own words are checked: not quotes, a forwarded message, your
signature, code, links, addresses, file names, words with numbers in them,
ALL CAPS, or the names of people you write to.

It's all done inside tuimail, with nothing to install and nothing sent
anywhere. British and American English are built in, each strict about its
own spelling (*organise* or *organize*), and your system's language picks one
(`LANG`). To choose yourself, or to add a language, set `languages` in the
config:

```toml
languages = ["en_GB", "es_ES"]
```

With several, a word is right if any of them has it. Any name but `en_GB` and
`en_US` is a Hunspell dictionary, the kind LibreOffice and Firefox use: put
its two files, `es_ES.aff` and `es_ES.dic`, in
`~/.config/tuimail/dictionaries`. On Linux the ones installed in
`/usr/share/hunspell` are found as well. If your system is set to a language
there's no dictionary for, nothing is marked until you add one.

Words you add are kept in `words.txt` in tuimail's data folder
(`~/Library/Application Support/tuimail` or `~/.local/share/tuimail`), one to
a line; take a line out to have the word marked again. **Ctrl+K › Check
spelling as you write** turns it all off or on (`spelling` in the config).

### Search

Type in the palette and choose "Search all mail". Operators: `from:`, `to:`,
`subject:`, `in:` (a folder), `account:`, `before:`, `after:`, `on:`,
`has:attachment`, `is:unread`, `is:read`, `is:starred`, and
`"quoted phrases"`. Trash and Spam are left out unless you ask for them with
`in:`. Words match the start of words anywhere in a message, its text
included, from the local index.

Dates are a year, a month or a day: `on:2014`, `on:2014-10`, `on:2014-10-05`.
`after:` has the date itself in it and `before:` stops short of it, as in
Gmail, so `after:2014-10 before:2015` is October to December 2014. They find
mail of any age without asking the server.

The text of mail older than a year isn't kept here, so a search can't see it.
**Ctrl+K › Search the server too** has the server look for the same words and
adds what it finds to the list; only which messages they are comes back, and
nothing is fetched until you open one. It never happens by itself.

### Mouse

Click to select, double-click to open, scroll what's under the pointer.
**Ctrl+click** and **Shift+click** pick several. Drag the edge of the
folders or the top of the reader to resize; a maximised message goes back to
the size you drag it to. Links, attachments and folded
quotes in a message can be clicked, and dragging over its text
[copies it](#copying-text).

## Themes

tuimail has one layout. It started as **Lantern**: deep ink with amber light
that fades across the selected row, a timeline rail with one node per message,
and initials for each sender. The rest are palettes on that layout: **Paper**
(warm paper and vermilion), **Mono** (strict greys), **Catppuccin Mocha** and
**Latte**, and **Tokyo Night**.

Below 100 columns the folders fold into a rail of icons and account dots;
below 64 they're hidden.

![The Paper look, with an HTML newsletter laid out in the terminal](docs/paper.png)

## Releases

```sh
scripts/release.sh --snapshot              # every release archive into dist/, nothing published
UNSIGNED=1 scripts/release.sh --snapshot   # the same, without signing or notarising
scripts/release.sh                         # tag the version, push the tag, publish the release
```

- **Before:** set `version` in `Cargo.toml` and commit it; that's the version
  that gets tagged.
- **What it does:** from a clean `main` matching origin, it runs the tests,
  tags and pushes, then goreleaser ([.goreleaser.yml](.goreleaser.yml))
  builds and publishes the archives on git.mills.io: macOS and Linux, amd64
  and arm64. It needs `GITEA_TOKEN` with the `write:repository` scope, and
  Go, rustup, zig and cargo-zigbuild.
- **Notes:** `docs/releases/<tag>.md` if it exists (or the file
  `NOTES=<file>` names), else the commits since the last tag.
- **Signing:** the macOS binaries are signed with a Developer ID and
  notarised by Apple. The signing files are described in
  [scripts/release.sh](scripts/release.sh).

## Licence

Dual-licensed under either of [MIT](LICENSE-MIT) or
[Apache 2.0](LICENSE-APACHE), at your option. Unless you say otherwise, any
contribution you make is under both, with no other terms.

The English dictionaries come from SCOWL, under
[its own licence](assets/dictionaries/LICENSE-SCOWL). Spelling is checked by
[spellbook](https://github.com/helix-editor/spellbook), unchanged, whose
source is there under the Mozilla Public License 2.0.
