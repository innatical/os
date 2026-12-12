<p align="center"><img src="docs/images/hero.png" alt="innatical OS: Your computer, minus the junk."></p>

<p align="center"><img src="docs/images/features.png" alt="Private by default. Updates itself. Fits right in."></p>

<p align="center"><img src="docs/images/apps.png" alt="The apps you already use."></p>

<p align="center"><img src="docs/images/server.png" alt="Your server, made simple."></p>

## On a server

```sh
curl -fsSL https://innatical.cloud/install | sudo sh
```

Then open `http://<your server>:8090` and enter the code from `sudo inn os setup-code`. No account needed. Link innatical Cloud if you want to reach it from anywhere.

## More

- [Running it on a server](docs/server.md): install, update, configure, and open your files from other computers
- [Security](docs/security.md)
- [Developing innatical OS](docs/development.md)
- [The desktop shell](docs/shell/README.md)

## License

[AGPL-3.0](LICENSE), except [`crates/innos-sdk`](crates/innos-sdk), which is [MIT](crates/innos-sdk/LICENSE) so apps built on it can use any license. Copyright Innatical, LLC. The innatical name and logo aren't covered. Allo, Inter and IBM Plex Mono are under the SIL Open Font License. Builds made without a Font Awesome Pro token use Font Awesome Free icons, which are under CC BY 4.0.
