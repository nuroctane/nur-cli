"""A stand-in for the Google Cloud SDK's `gcloud`, scripted for the calls nur
makes: an application-default access token and the configured project."""

import sys

args = sys.argv[1:]
if args[:3] == ["auth", "application-default", "print-access-token"]:
    print("ya29.e2e-adc-token")
elif args[:3] == ["config", "get-value", "project"]:
    print("e2e-project")
else:
    print(f"fake gcloud: unscripted call {args}", file=sys.stderr)
    sys.exit(2)
