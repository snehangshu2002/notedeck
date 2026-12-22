# Setting up Google for NoteDeck

Google sync is optional. To use it, NoteDeck needs a **client ID** and **client secret** that
identify it to Google. If your build has none, make your own. It takes a few minutes.

Menu names in the Google Cloud console change from time to time. The steps below follow Google's
help pages, but were not tried in the console by the NoteDeck project; if a name differs, search
for it in the console's search box.

## Make your own client

1. **Create a project.** Open <https://console.cloud.google.com>, sign in, and create a new project
   (any name, for example `NoteDeck`). Keep it selected for the next steps.
2. **Turn on the two APIs.** Menu > **APIs & Services** > **Library** > **Google Workspace**. Open
   **Google Tasks API** and press **Enable**. Do the same for **Google Calendar API**.
3. **Set up the consent screen.** Menu > **Google Auth platform** > **Branding** >
   **Get Started**. Enter an app name and your email address. For the audience choose **External**.
   Enter a contact email, accept Google's data policy and press **Create**.
4. **Publish it.** Menu > **Google Auth platform** > **Audience** > **Publish app**. The status
   should read **In production**. Do this: in **Testing**, Google ends your sign-in after 7 days
   and only the test users you list can sign in.
5. **Create the client.** Menu > **Google Auth platform** > **Clients** > **Create Client**.
   Application type: **Desktop app**. Press **Create**.
6. **Copy the client ID and secret at once**, or download the file Google offers. Google may show
   the full secret only this one time (if you lose it, add a new secret to the client). Whether that
   is so for desktop clients is not confirmed, so don't count on seeing it again.
7. **In NoteDeck:** **Settings** > **Google** > **Advanced: use my own client ID**. Paste
   **Client ID** and **Client secret**, press **Save**, then **Sign in with Google**.

Keep the secret private and don't put it in your notes or a repository.

**The warning when you sign in.** Because Google has not checked your app, it may show that the app
is unverified. For a client you made yourself you can continue (usually through **Advanced**, then
the link naming your app; not confirmed in current Google help).

To change the client later, disconnect first.

## For maintainers: the client built into releases

A client can be compiled into NoteDeck, so users only press **Sign in with Google**. The values are
read when the app is **built**:

```bash
cd src-tauri
export NOTEDECK_GOOGLE_CLIENT_ID='<client ID>'
export NOTEDECK_GOOGLE_CLIENT_SECRET='<client secret>'
cargo tauri build      # or: cargo tauri dev
```

For releases, add secrets with the same two names in the GitHub repository (**Settings** >
**Secrets and variables** > **Actions**). `.github/workflows/build.yml` passes them to the build
steps only. Without them (for example in a fork) the build works, and users need their own client.
Never commit the values.

* **A desktop client's secret is not confidential.** Anyone can read it out of a released program.
  The sign-in is protected by PKCE and by the browser returning to a one-time address on your own
  computer. Don't reuse the client for anything that relies on the secret.
* **Until Google verifies the app**, users see the "unverified app" warning if it asks for
  sensitive scopes, and only 100 users in total can sign in. The count is over the project's whole
  life and cannot be reset.
* **Verification** (before a wide release) needs a home page, a privacy policy, a domain you have
  verified, a reason for each sensitive scope and a demo video. See Google's
  [sensitive scope verification](https://developers.google.com/identity/protocols/oauth2/production-readiness/sensitive-scope-verification)
  page. The console's **Data Access** page shows how Google classes each scope; add the scopes
  below there.

## What NoteDeck asks for

Not confirmed: which of these Google classes as sensitive (the console's **Data Access** page shows
it), and whether your own client must list them there. If sign-in shows an unexpected warning, add
them under **Data Access** > **Add or Remove Scopes**.

| Scope | When | Why |
|---|---|---|
| `openid`, `email` | always | Show which account is signed in, and notice a different one |
| `.../auth/tasks` | Tasks ticked | Read your task lists; create, change and delete tasks |
| `.../auth/calendar.events` | Calendar ticked | Read, create, change and delete events |
| `.../auth/calendar.calendarlist.readonly` | Calendar ticked | List your calendars with their colours, access rights and default reminders |

The full names start with `https://www.googleapis.com/auth/`.
