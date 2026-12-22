# SPDX-License-Identifier: MIT OR Apache-2.0
# Copyright (c) lapoule.dev
"""Detach billing from the lab project once its budget reports a cost at or above the cap.

A budget only notifies; this is what makes the cap a stop (Google's "cap costs" pattern). Detaching billing
stops every billable resource of the project (VMs are shut down, data may be deleted after a grace period); it
is undone by relinking the billing account by hand.
"""

import base64
import json
import os

import functions_framework
from googleapiclient import discovery

PROJECT = os.environ["PROJECT"]
CAP = float(os.environ["CAP"])  # in the billing account's currency


@functions_framework.cloud_event
def stop_billing(event):  # noqa: ANN001, ANN201
    data = json.loads(base64.b64decode(event.data["message"]["data"]).decode())
    cost = float(data.get("costAmount", 0.0))
    if cost < CAP:
        print(f"cost {cost:.2f} below cap {CAP:.2f}: nothing to do")
        return
    billing = discovery.build("cloudbilling", "v1", cache_discovery=False)
    name = f"projects/{PROJECT}"
    info = billing.projects().getBillingInfo(name=name).execute()
    if not info.get("billingEnabled"):
        print("billing already detached")
        return
    billing.projects().updateBillingInfo(name=name, body={"billingAccountName": ""}).execute()
    print(f"cost {cost:.2f} reached cap {CAP:.2f}: billing detached from {name}")
