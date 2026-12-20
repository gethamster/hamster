# Register a Mac for builds

Use a signed-in Mac desktop with the Command Line Tools and a current Rust toolchain.
The Studio release includes the Rust installer, the CLI sources and their dependency lock.
Cargo needs access to the locked crates on first use. Registration needs no cloud credentials.

## Install or update

Get the installer SHA-384 pin from the operator who verified the Studio release.
Replace the example address and pin with those from that release. Run the following in a
private temporary directory. The digest check must pass before compiling the installer.

```sh
curl -fsS https://studio.example.org/api/v1/build-runners/install.rs -o install.rs &&
  test "$(/usr/bin/openssl dgst -sha384 -r install.rs)" = "<96 hex digits> *install.rs" &&
  rustc --edition 2024 install.rs -o install &&
  ./install
```

The installer checks the SHA-384 digest of the embedded inputs, builds the locked CLI
and runs it before replacing `~/.local/bin/hamster` atomically. To update, repeat with the
new verified release pin and no registration arguments. The next service start uses
the replacement. A changed executable may need access approved in Keychain again.

## Register once

Run `~/.local/bin/hamster build register` and enter the same instance address.
For first install, passing `build register --url https://studio.example.org` to
`./install` performs both steps in one invocation. Open the printed link on any
device. An instance administrator must compare the code and fingerprint with the
Mac and choose projects they manage. Release permission starts off for every project.

The private P-384 key stays in the local login Keychain with its application access
controls. The CLI signs with SHA-384 and never exports the private key. The launch
agent stores only the program path, instance and runner ID. A desktop login with
an unlocked Keychain is required to start after a Mac restart.
