"""Weekly wall-clock handoffs and one-off replacements for the alert forwarder."""
from bisect import bisect_right
from datetime import datetime, timedelta, timezone
import re
from zoneinfo import ZoneInfo


EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)


def instant(value):
    """Parse an absolute ISO timestamp, refusing timezone-less local times."""
    if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d(\.\d{1,3})?)?(Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)", value):
        raise ValueError("include a date, clock time and UTC offset")
    dt = datetime.fromisoformat(value.replace("Z", "+00:00"))
    return (dt - EPOCH) // timedelta(milliseconds=1)


class Schedule:
    def __init__(self, config, members):
        if set(config) - {"timeZone", "members", "shifts", "overrides"}:
            raise ValueError("unknown rotation field")
        self.zone = ZoneInfo(config["timeZone"])
        self.members = members
        shifts = config["shifts"]
        if not isinstance(shifts, list) or not 1 <= len(shifts) <= 168:
            raise ValueError("expected 1 to 168 shifts")
        handoffs = {}
        for row in shifts:
            if set(row) != {"days", "at", "member"} or row["member"] not in members:
                raise ValueError("invalid shift")
            if not re.fullmatch(r"(?:[01]\d|2[0-3]):[0-5]\d", row["at"]):
                raise ValueError("invalid shift time")
            hour, minute = map(int, row["at"].split(":"))
            if not isinstance(row["days"], list) or not 1 <= len(row["days"]) <= 7:
                raise ValueError("expected weekdays")
            for day in row["days"]:
                if type(day) is not int or not 1 <= day <= 7:
                    raise ValueError("expected ISO weekday")
                key = (day - 1) * 1440 + hour * 60 + minute
                if key in handoffs:
                    raise ValueError("duplicate shift start")
                handoffs[key] = row["member"]
        self.handoffs = handoffs
        self.starts = sorted(handoffs)
        replacements = config.get("overrides", [])
        if not isinstance(replacements, list) or len(replacements) > 128:
            raise ValueError("expected up to 128 overrides")
        self.overrides = []
        for row in replacements:
            if set(row) != {"start", "end", "member"} or row["member"] not in members:
                raise ValueError("invalid override")
            start, end = instant(row["start"]), instant(row["end"])
            if start >= end:
                raise ValueError("empty override")
            self.overrides.append((start, end, row["member"]))
        self.overrides.sort()
        for previous, current in zip(self.overrides, self.overrides[1:]):
            if previous[1] > current[0]:
                raise ValueError("overlapping overrides")

    def at(self, ms):
        for start, end, member in self.overrides:
            if start <= ms < end:
                return member
        local = (EPOCH + timedelta(milliseconds=ms)).astimezone(self.zone)
        key = local.weekday() * 1440 + local.hour * 60 + local.minute
        # The last handoff of the previous week covers Monday before the first.
        return self.handoffs[self.starts[bisect_right(self.starts, key) - 1]]
