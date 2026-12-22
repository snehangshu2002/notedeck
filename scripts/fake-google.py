#!/usr/bin/env python3
"""A pretend Google for trying NoteDeck by hand: sign-in, Tasks and Calendar.

    python3 scripts/fake-google.py            # prints the address to use
    cd src-tauri && NOTEDECK_GOOGLE_FAKE=http://127.0.0.1:8642 cargo tauri dev

Only a debug build of NoteDeck reads NOTEDECK_GOOGLE_FAKE. The server listens on 127.0.0.1
only, keeps everything in memory (stop it and it is gone) and holds invented data.

Change things as somebody using Google would:

    curl -s http://127.0.0.1:8642/ctl                     # everything, and the writes so far
    curl -s http://127.0.0.1:8642/ctl -d '{"task": "task-1", "fields": {"title": "New words"}}'
    curl -s http://127.0.0.1:8642/ctl -d '{"task": "task-1", "fields": {"deleted": true}}'
    curl -s http://127.0.0.1:8642/ctl -d '{"calendar": "demo@example.com", "event": "plan", "fields": {"summary": "Moved"}}'

A field set to null is removed. It is much simpler than Google: no real checks of tokens, no
rate limits, and repeating events only daily or weekly with a COUNT. It is not a reference for
how Google behaves.
"""

import argparse
import base64
import copy
import datetime as dt
import json
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOCK = threading.Lock()
ME = "demo@example.com"
TEAM = "team@group.example.com"


def now_utc():
    return dt.datetime.now(dt.timezone.utc)


class Google:
    def __init__(self):
        self.last = now_utc()
        self.seq = 0
        self.made = 0
        self.codes = {}
        self.writes = []
        self.lists = [{"id": "demo-list", "title": "My Tasks"}, {"id": "demo-errands", "title": "Errands"}]
        self.tasks = {}  # id -> (list, task)
        self.events = {}  # (calendar, id) -> (number of its last change, event)
        self.calendars = [
            calendar(ME, "Demo calendar", "#3366cc", "owner", primary=True),
            calendar(TEAM, "Demo team", "#2e7d32", "writer"),
        ]
        today = dt.date.today()
        day = lambda n: (today + dt.timedelta(days=n)).isoformat() + "T00:00:00.000Z"
        self.add_task("demo-list", {"title": "Water the plants", "due": day(0)})
        self.add_task("demo-list", {"title": "Read the manual"})
        self.add_task("demo-errands", {"title": "Buy stamps #home", "due": day(2)})
        self.put(ME, event("plan", "Planning", 0, 10, ME, location="Room 1", description="Invented."))
        self.put(ME, event("lunch", "Lunch", 1, 12, ME))
        guests = [{"email": ME, "self": True, "organizer": True}, {"email": "guest@example.com"}]
        self.put(ME, event("review", "Review with a guest", 2, 15, ME, attendees=guests))
        self.put(TEAM, event("standup", "Stand-up", 0, 9, TEAM, recurrence=["RRULE:FREQ=DAILY;COUNT=10"]))
        holiday = {"id": "holiday", "summary": "All day", "organizer": {"email": ME},
                   "start": {"date": (today + dt.timedelta(days=3)).isoformat()},
                   "end": {"date": (today + dt.timedelta(days=4)).isoformat()}}
        self.put(ME, holiday)

    # ---------------------------------------------------------- tasks

    def stamp(self):
        """The time of a change, always later than the one before."""
        self.last = max(now_utc(), self.last + dt.timedelta(milliseconds=1))
        return self.last.strftime("%Y-%m-%dT%H:%M:%S.") + "%03dZ" % (self.last.microsecond // 1000)

    def add_task(self, list_id, task):
        self.made += 1
        task = dict(task, id="task-%d" % self.made, position="%08d" % self.made, updated=self.stamp())
        task.setdefault("status", "needsAction")
        self.tasks[task["id"]] = (list_id, task)
        return task

    def change_task(self, task_id, fields):
        task = self.tasks[task_id][1]
        merge(task, fields)
        task["updated"] = self.stamp()
        return task

    # ---------------------------------------------------------- events

    def put(self, cal, item):
        self.seq += 1
        item.setdefault("status", "confirmed")
        item.setdefault("eventType", "default")
        item["etag"] = '"%d"' % self.seq
        item["htmlLink"] = "https://www.google.com/calendar/event?eid=" + item["id"]
        item["updated"] = self.stamp()
        organizer = item.get("organizer", {})
        if "email" in organizer:
            organizer["self"] = organizer["email"] == cal
        self.events[(cal, item["id"])] = (self.seq, item)
        return item

    def cancel(self, cal, event_id):
        item = self.get(cal, event_id)
        gone = {"id": event_id, "status": "cancelled"}
        for key in ("recurringEventId", "originalStartTime"):
            if key in item:
                gone[key] = item[key]
        self.seq += 1
        self.events[(cal, event_id)] = (self.seq, gone)

    def get(self, cal, event_id):
        if (cal, event_id) in self.events:
            return copy.deepcopy(self.events[(cal, event_id)][1])
        series = event_id.rsplit("_", 1)[0]
        master = self.events.get((cal, series))
        if master and master[1]["status"] == "cancelled":
            return {"id": event_id, "status": "cancelled"}
        return next((e for e in self.single(cal) if e["id"] == event_id), None)

    def single(self, cal):
        """Every occurrence of the events of a calendar."""
        stored = [e for (c, _), (_, e) in self.events.items() if c == cal]
        out = []
        for e in stored:
            rule = (e.get("recurrence") or [None])[0]
            if rule is None:
                if "recurringEventId" not in e:
                    out.append(e)
                continue
            if e["status"] == "cancelled":
                continue
            step = 7 if "FREQ=WEEKLY" in rule else 1
            count = int(rule.split("COUNT=")[1].split(";")[0]) if "COUNT=" in rule else 60
            for n in range(count):
                start = shifted(e["start"], n * step)
                changed = next((x for x in stored if x.get("recurringEventId") == e["id"]
                                and instant(x.get("originalStartTime", {"date": "1970-01-01"})) == instant(start)), None)
                if changed:
                    out.append(changed)
                    continue
                one = copy.deepcopy(e)
                del one["recurrence"]
                one.update(id="%s_%d" % (e["id"], n), recurringEventId=e["id"], originalStartTime=start,
                           start=start, end=shifted(e["end"], n * step))
                out.append(one)
        return [copy.deepcopy(e) for e in out if e["status"] != "cancelled"]


def calendar(cal_id, name, colour, role, primary=False):
    return {"id": cal_id, "summary": name, "primary": primary, "selected": True, "accessRole": role,
            "backgroundColor": colour, "foregroundColor": "#ffffff",
            "defaultReminders": [{"method": "popup", "minutes": 10}]}


def event(event_id, title, days, hour, organizer, **more):
    day = dt.date.today() + dt.timedelta(days=days)
    start = dt.datetime.combine(day, dt.time(hour)).astimezone()
    item = {"id": event_id, "summary": title, "organizer": {"email": organizer}, "reminders": {"useDefault": True},
            "start": {"dateTime": start.isoformat()}, "end": {"dateTime": (start + dt.timedelta(hours=1)).isoformat()}}
    item.update(more)
    return item


def parse_time(text):
    return dt.datetime.fromisoformat(text.replace("Z", "+00:00"))


def instant(value):
    if "date" in value:
        return dt.datetime.fromisoformat(value["date"] + "T00:00:00+00:00")
    return parse_time(value["dateTime"])


def shifted(value, days):
    value = dict(value)
    if "date" in value:
        value["date"] = (dt.date.fromisoformat(value["date"]) + dt.timedelta(days=days)).isoformat()
    else:
        value["dateTime"] = (parse_time(value["dateTime"]) + dt.timedelta(days=days)).isoformat()
    return value


def merge(into, patch):
    """Google's patch: objects merge, lists are replaced, null removes."""
    for key, value in patch.items():
        if value is None:
            into.pop(key, None)
        elif isinstance(value, dict) and isinstance(into.get(key), dict):
            merge(into[key], value)
        else:
            into[key] = value


def error(status, reason):
    return status, {"error": {"code": status, "errors": [{"reason": reason}]}}


def page(items, query, extra=None):
    size = max(1, int(query.get("maxResults", "100")))
    start = int(query.get("pageToken", "0"))
    body = dict(extra or {}, items=items[start:start + size])
    if start + size < len(items):
        body["nextPageToken"] = str(start + size)
        body.pop("nextSyncToken", None)
    return 200, body


def tasks_api(google, method, parts, query, body):
    if parts == ["users", "@me", "lists"]:
        return page(google.lists, query)
    if len(parts) < 3 or parts[0] != "lists" or parts[2] != "tasks":
        return error(404, "notFound")
    list_id = parts[1]
    if not any(x["id"] == list_id for x in google.lists):
        return error(404, "notFound")
    if len(parts) == 3:
        if method == "POST":
            return 200, google.add_task(list_id, body)
        items = [t for (l, t) in google.tasks.values() if l == list_id
                 and t["updated"] >= query.get("updatedMin", "")
                 and (query.get("showDeleted") == "true" or not t.get("deleted"))
                 and (query.get("showCompleted") != "false" or t["status"] != "completed")]
        return page(items, query)
    found = google.tasks.get(parts[3])
    if not found or found[0] != list_id:
        return error(404, "notFound")
    if method == "PATCH":
        return 200, google.change_task(parts[3], body)
    if method == "DELETE":
        google.change_task(parts[3], {"deleted": True})
        return 204, None
    return 200, found[1]


def calendar_api(google, method, parts, query, body, if_match):
    if parts == ["users", "me", "calendarList"]:
        return page(google.calendars, query)
    if len(parts) < 3 or parts[0] != "calendars" or parts[2] != "events":
        return error(404, "notFound")
    cal = parts[1]
    if not any(c["id"] == cal for c in google.calendars):
        return error(404, "notFound")
    event_id = parts[3] if len(parts) > 3 else None
    if method != "GET" and query.get("sendUpdates") not in ("all", "none"):
        return error(400, "invalid")
    if method == "POST":
        new_id = body.get("id") or "made%d" % (google.seq + 1)
        if (cal, new_id) in google.events:
            return error(409, "duplicate")
        return 200, google.put(cal, dict(body, id=new_id, organizer={"email": cal}))
    if method in ("PATCH", "DELETE"):
        item = google.get(cal, event_id)
        if item is None:
            return error(404, "notFound")
        if item["status"] == "cancelled":
            return error(410, "deleted")
        if if_match and if_match != item["etag"]:
            return error(412, "conditionNotMet")
        if method == "DELETE":
            google.cancel(cal, event_id)
            return 204, None
        merge(item, body)
        return 200, google.put(cal, item)
    if event_id:
        item = google.get(cal, event_id)
        return (200, item) if item else error(404, "notFound")
    token = {"nextSyncToken": "s%d" % google.seq}
    if "syncToken" in query:
        since = int(query["syncToken"].lstrip("s") or 0)
        return page([e for (c, _), (n, e) in google.events.items() if c == cal and n > since], query, token)
    if query.get("singleEvents") == "true":
        low, high = parse_time(query["timeMin"]), parse_time(query["timeMax"])
        items = [e for e in google.single(cal) if instant(e["end"]) > low and instant(e["start"]) < high]
        return page(sorted(items, key=lambda e: instant(e["start"])), query)
    return page([e for (c, _), (_, e) in google.events.items() if c == cal], query, token)


def sign_in(google, method, path, query, body):
    if path == "/auth":
        code = "code-%d" % (len(google.codes) + 1)
        google.codes[code] = (query.get("scope", ""), query.get("client_id", ""))
        back = query["redirect_uri"] + "?" + urllib.parse.urlencode({"state": query["state"], "code": code})
        return 302, back
    if path == "/revoke":
        return 200, {}
    answer = {"access_token": "demo-access", "expires_in": 3600, "token_type": "Bearer"}
    if body.get("grant_type") == "authorization_code":
        if body.get("code") not in google.codes:
            return 400, {"error": "invalid_grant"}
        scope, client = google.codes[body["code"]]
        claims = {"iss": "https://accounts.google.com", "aud": client, "exp": 4000000000, "sub": "demo-1", "email": ME}
        payload = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
        answer.update(refresh_token="demo-refresh", scope=scope, id_token="e30.%s.c2ln" % payload)
    return 200, answer


def control(google, body):
    """What somebody using Google would do; see the top of this file."""
    if "task" in body:
        google.change_task(body["task"], body["fields"])
    elif "event" in body:
        item = google.get(body["calendar"], body["event"])
        if body["fields"].get("deleted"):
            google.cancel(body["calendar"], body["event"])
        else:
            merge(item, body["fields"])
            google.put(body["calendar"], item)
    elif "add_task" in body:
        google.add_task(body.get("list", "demo-list"), body["add_task"])
    return 200, {
        "tasks": [dict(t, list=l) for (l, t) in google.tasks.values()],
        "events": [dict(e, calendar=c) for (c, _), (_, e) in google.events.items()],
        "writes": google.writes,
    }


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def handle_any(self):
        url = urllib.parse.urlsplit(self.path)
        query = dict(urllib.parse.parse_qsl(url.query))
        raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        # Only this computer, and not a web page reaching it under another name.
        if (self.headers.get("Host") or "").split(":")[0] != "127.0.0.1":
            return self.reply(403, {})
        try:
            if "x-www-form-urlencoded" in (self.headers.get("Content-Type") or "") and url.path != "/ctl":
                body = dict(urllib.parse.parse_qsl(raw.decode()))
            else:
                body = json.loads(raw) if raw else {}
            with LOCK:
                status, answer = self.route(url.path, query, body)
                # Encoded while nothing changes underneath.
                data = answer if status == 302 else None if answer is None else json.dumps(answer).encode()
        except (KeyError, ValueError, TypeError, AttributeError):
            status, data = 400, json.dumps({"error": "invalid"}).encode()
        self.reply(status, data)

    def reply(self, status, data):
        self.send_response(status)
        if status == 302:
            self.send_header("Location", data)
            data = b""
        elif isinstance(data, dict):
            data = json.dumps(data).encode()
        data = data or b""
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def route(self, path, query, body):
        google, method = self.server.google, self.command
        if path == "/ctl":
            return control(google, body)
        if path in ("/auth", "/token", "/revoke"):
            return sign_in(google, method, path, query, body)
        parts = [urllib.parse.unquote(p) for p in path.split("/")[3:]]
        if method != "GET":
            google.writes.append([method, path, body])
        if path.startswith("/tasks/v1/"):
            return tasks_api(google, method, parts, query, body)
        if path.startswith("/calendar/v3/"):
            return calendar_api(google, method, parts, query, body, self.headers.get("If-Match"))
        return error(404, "notFound")

    do_GET = do_POST = do_PATCH = do_PUT = do_DELETE = handle_any


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=8642, help="0 picks a free one")
    args = parser.parse_args()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    server.google = Google()
    print("NOTEDECK_GOOGLE_FAKE=http://127.0.0.1:%d" % server.server_port, flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
