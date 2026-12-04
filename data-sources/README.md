# US equity exchange sessions

The compiled calendar uses the sorted UTC-normalized dates of XNYS regular trading sessions from 1990-01-01 through 2035-12-31. Early-close dates count as sessions. The list was generated with the Apache-2.0-licensed exchange_calendars 4.13.4 project. Its future dates follow the rules available when the release was generated. [Source](https://github.com/gerrymanoim/exchange_calendars)

To regenerate the same list in a Python environment with that package version installed, run the following from the Rust project directory.

```python
from pathlib import Path
import exchange_calendars as xc

calendar = xc.get_calendar("XNYS", start="1990-01-01", end="2035-12-31")
days = calendar.sessions.strftime("%Y-%m-%d").tolist()
Path("data-sources/xnys-sessions.txt").write_text("\n".join(days) + "\n")
```
