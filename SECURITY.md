# Security policy

OpenDive controls your mouse and keyboard and can send screenshots to a model provider, so security reports are taken seriously.

## Reporting a vulnerability

Please **do not open a public issue** for a security problem. Use GitHub's private reporting instead: go to the repository's **Security** tab and choose **Report a vulnerability**.

Include what you found, how to reproduce it, and what an attacker could do. You can expect a first reply within a week.

## What counts

- Ways to make OpenDive run a command the safety gate should block or confirm.
- Leaking an API key, screenshot or typed text to somewhere it should not go.
- Code execution through a crafted model reply or a crafted screen.

## Things to know

- API keys are kept in Windows Credential Manager, not in files.
- With screen access on, a screenshot of the main display is sent to the model provider on every step. Password fields are not masked yet.
- Windows speech recognition sends audio to Microsoft's online speech service.
- There is no telemetry.

## Supported versions

Only the latest release receives fixes.
