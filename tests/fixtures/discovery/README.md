# TLS test fixture

`certificate.der` is a self-signed certificate for `127.0.0.1`.
`private-key.der` is its disposable test key in PKCS#8 format. It is public test data and must never be used outside the local test server.

The discovery tests verify that the normal client rejects this certificate, that an explicit per-scan exception can discover the service, and that the next normal scan still rejects it. These files do not add a trusted certificate to the host or production client.
