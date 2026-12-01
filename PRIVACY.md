# Wakezilla privacy policy

The Wakezilla team does not collect personal information or usage data from
people who run the self-hosted application. Wakezilla does not send telemetry,
machine details, or access history to a server operated by the project.

## Data on your proxy

Your proxy stores the names, IP and MAC addresses, and port settings of the
machines you configure in `machines.json` by default. Its access history can
also include the time of a connection and the connecting client's IP address.
People with access to your proxy's dashboard or API can view this history.

By default, the proxy keeps up to 2,000 visits per service in
`access_history.json`. To stop recording new visits, set `max_access_records`
to `0` in the `[storage]` section of `config.toml` and restart the proxy.
To clear existing history, stop the proxy, delete the file specified by
`storage.access_history_path`, and start the proxy again.

## Network connections

When you start discovery, the proxy contacts devices on the selected network
to identify machines and services. It forwards connections to the destinations
you configure and sends wake or shutdown requests according to your settings.

The official installer downloads releases from GitHub. Some Wakezilla commands
also check GitHub for updates at startup. GitHub receives the public IP address
of the connection, and the update check includes the Wakezilla version. If you
set `GITHUB_TOKEN`, the updater uses it to authenticate its requests to GitHub.
Use `--no-update-check` to skip the automatic startup check. [GitHub's privacy
statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement)
