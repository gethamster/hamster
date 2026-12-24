# Register a Mac for builds

Use a signed-in Mac desktop running macOS 12 or later. Replace the example address
in both commands with your instance’s HTTPS address.

```sh
curl -fsSL https://studio.example.org/install.sh | sh
hamster build register --url https://studio.example.org
```

The installer chooses the Apple silicon or Intel download. It checks the signed
release track, the signed Mac manifest for that track’s Linux Studio revision,
and the SHA-384 digest of the binary. The active release keys use P-384.
It installs in a writable bin directory on your PATH. If only the system location
is available, macOS asks for administrator access to install in /usr/local/bin.

Installation and registration need no compiler or cloud credentials. The builds
you accept still need their own tools on the Mac.

## Approve the Mac

Open the link on any device. An instance administrator must compare both the
code and the SHA-384 fingerprint with the Mac and choose projects they manage.
Release permission starts off for every project.

The private P-384 key stays in the login Keychain. The CLI signs with SHA-384
and never exports the private key. The launch agent stores only the program
path, instance and runner ID. Sign in to the desktop and unlock the Keychain
after restarting the Mac.

## Update

Repeat the first command. The next service start uses the replacement.
Keychain may ask you to approve access again. For an early release, use
`SYSTEM_TRACK=early-release sh` in place of `sh` after the pipe.

## If the Mac takes no build

The runner writes the reason to the system log. This shows the last hour:

```sh
log show --last 1h --predicate 'process == "logger" AND eventMessage BEGINSWITH "Hamster build runner"'
```
