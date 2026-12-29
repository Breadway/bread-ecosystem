# bread-auth

Asks for passwords on Bread OS. One program in the background, with one window:

- **Administrator rights:** it is polkit's agent. polkit and its helper check
  the password and decide.
- **The keyring:** it is the prompter of [oo7](https://github.com/linux-credentials/oo7),
  which keeps the passwords. It speaks what GNOME's prompter does.

`bread-auth --passwords` opens a page with the saved passwords, to see, copy or
delete them. A copied password is marked, so that clipboard histories can leave
it out.

Only one question is on the screen at a time. Its own copies of a password are
wiped after use. The text field of the toolkit may keep one for a while.

It is its own workspace, since only this needs Slint:

    cargo test --locked
    cargo build --release --locked
