"""Bounded reads from public catalogue and anchor endpoints."""

import json

from .errors import NetworkError


PUBLIC_BODY_LIMIT = 1_000_000


def _reject_redirect(response, *args, **kwargs):
    if 300 <= response.status_code < 400:
        response.close()
        raise NetworkError(f"Endpoint returned HTTP {response.status_code}; redirects are not allowed")


def fetch_body(request, url, *, allow_403=False, **kwargs):
    # Requests prepares a next request for redirects even with allow_redirects=False.
    # Reject in the response hook so it cannot buffer the redirect body first.
    response = request(
        url, stream=True, allow_redirects=False, hooks={"response": _reject_redirect}, **kwargs
    )
    try:
        _reject_redirect(response)
        if not (allow_403 and response.status_code == 403):
            response.raise_for_status()
        body = bytearray()
        for chunk in response.iter_content(chunk_size=8192):
            if len(body) + len(chunk) > PUBLIC_BODY_LIMIT:
                raise NetworkError("Endpoint response is too large")
            body.extend(chunk)
        return body
    finally:
        response.close()


def fetch_json(request, url, **kwargs):
    return json.loads(fetch_body(request, url, **kwargs))
