# Invitation eval evidence

Written contracts only: no live invitation evaluation has been run.
The [contracts](../../docs/invite-eval-contracts.md) define **21 bot Evals**;
[13-invite](../../web/src/flows/13-invite.json) contains **21 authored bot
illustrations and no browser-only steps**. These are examples, not recordings or
execution evidence. Together with 34 COL rules, the registered total is **55**.

## Scenario checklist

| Rule | Status | Evidence / next proof |
| --- | --- | --- |
| INV-01 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-02 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-03 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-04 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-05 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-12 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-13 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-15 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-16 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-19 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-20 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-22 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-23 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-24 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-25 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-26 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-27 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-29 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-30 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-31 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |
| INV-32 | NOT RUN | Run the illustrated request and required unpictured branches; prove all effects and forbidden effects without simulated prerequisites. |

## Delivery boundaries

INV-06 and INV-28 are removed: known/unknown email failures without a customer
trigger require server fault-injection tests, not live bot Evals. INV-10's
access-grant fault/retry and mail-configuration failures are also server tests.
INV-15 retains only natural incomplete-address clarification; raw-field lists and
display-name wrappers belong to the validator server test, not fabricated chat.

INV-07–09, INV-11, INV-14, INV-17–18 and INV-21 are not Evals. All eleven
previously written browser-only steps were removed from 13-invite; joining remains
in existing Studio/browser journeys. INV-13 evaluates bot guidance only. There
are no INV-33–35 contracts, registrations, ledger rows or browser copies.

The [contract map](../../docs/invite-eval-contracts.md#contract-map-and-delivery-slices)
separates live invitation capability from this client's guidance defaults and
server-only tests. Client defaults do not bind another authorized client's
workflow. A live runner must retain actual operations, results and before/after
state for every positive and forbidden effect; inaccessible prerequisites must
be reported, never simulated. All rules remain NOT RUN.

The [recorded follow-ups](../../docs/invite-eval-contracts.md#recorded-follow-ups)
retain current UI omissions, absent resend limits, organization-removal limits,
hosted read-only Member access, existing self-hosted joining/signup behavior,
the difference from `3-teammate/marcus-creates-an-account-and-joins`, and INV-16's
pending precedent check. None is fabricated evaluation evidence or a newly
approved product policy.
