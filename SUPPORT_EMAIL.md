# Support email: forwarding Bingle messages by email

Bingle messages sent to a support handle can be forwarded to an ordinary mailbox, so the operator
sees them without running a Bingle client (epic #63). Two programs share a **Maildir**, a folder of
one-file-per-message email:

1. `bingle_cli logclient` runs as the support account and writes each message it receives into the
   Maildir as an email.
2. `scripts/mailer.sh` sends each email in the Maildir through Amazon Simple Email Service (SES),
   and deletes it once SES accepts it.

Email is one-way: replying to a forwarded email does not reach the sender. Reply with
`bingle_cli chat` or the app.

## Running the pipeline

Start both on the same Maildir, in two terminals or as two services:

```bash
bingle_cli logclient --state_file support_state.json --maildir support_maildir --from relay@example.com --spam-limit 20 --node-file nodely_deployed_mainnet_node.json --stun-servers-file stunservers.txt
```

```bash
SES_REGION=ca-central-1 SES_RELAY_FROM=relay@example.com SES_SMTP_USER=<user> SES_SMTP_PASS=<password> scripts/mailer.sh helpdesk@example.com support_maildir
```

- On its first run `logclient` needs the account's recovery phrase (and `--handle` to register a
  new account); see the [developer guide](DEVELOPER.md#receiving-messages-for-a-mailer-logclient).
  Afterwards the state file is enough. Pass the phrase in a file, with `--passphrase-file <path>
  --remove-passphrase-file`, or in the `BINGLE_PASSPHRASE` environment variable, rather than as
  `--passphrase <text>`, which other processes on the host can read; see
  [Passing the account phrase](DEVELOPER.md#passing-the-account-phrase).
- `--from` (for `logclient`) and `SES_RELAY_FROM` (for the mailer) must be the same verified SES
  address.
- Either side can be stopped and restarted on its own: messages wait in the Maildir.

### The mailer

```bash
scripts/mailer.sh [--once] <to_email> <maildir>
```

Every `MAILER_INTERVAL` seconds it sends each file in `<maildir>/new/`, oldest first, adding a
`To: <to_email>` header (`logclient` leaves the recipient to the mailer). `--once` makes one pass
and exits, with status 1 if any file is left in `new/`. SIGINT or SIGTERM stops it after the current
send.

| Variable | Meaning |
| --- | --- |
| `MAILER_SEND` | `smtp` (default): send with `curl` to the SES Simple Mail Transfer Protocol (SMTP) endpoint. `ses-api`: send with `aws sesv2 send-email` using the ambient AWS credentials, such as an ECS task role. |
| `MAILER_INTERVAL` | Seconds between passes; default 10. |
| `SES_REGION` | The SES region, for example `ca-central-1`. Required. |
| `SES_RELAY_FROM` | The envelope sender: the verified SES address `logclient --from` writes. Required. |
| `SES_SMTP_USER`, `SES_SMTP_PASS` | SES SMTP credentials. Required for `smtp`; not used by `ses-api`. |

The mailer never logs the SMTP password.

## What happens when a send fails

| Outcome | Examples | What the mailer does |
| --- | --- | --- |
| Accepted | | Deletes the file. |
| May clear later | No network, SES throttling, a temporary `4xx` reply, wrong SMTP credentials, an address not verified in SES | Logs a warning and leaves the file in `new/`; it is retried on every pass until it goes. |
| Rejected for its content | An SMTP `5xx` reply to the message itself, or an SES API `MessageRejected` error | Logs an error and moves the file to `<maildir>/failed/`, so later messages are not held up. |

A login problem or an unverified address would reject every message, so those are retried rather
than failed: fix the setup and the queue drains by itself. To retry a failed message after fixing
the cause, move it back:

```bash
mv support_maildir/failed/* support_maildir/new/
```

**What the state file keeps.** Once `logclient` has written a message into the Maildir, it removes
the message from its state file's history and keeps only its message ID, the time, and a digest
that lets it drop a second copy of the message. These entries expire after 30 days. The text, the
sender's signature and the send time are not kept, so once the mailer has sent the email and a
moderator has deleted it, the gateway holds no copy of the message. The account's contacts still
list who has written. A state file from an older `logclient` has its history's text removed in the
same way on the first start after upgrading. See the
[developer guide](DEVELOPER.md#receiving-messages-for-a-mailer-logclient) for details.

If `logclient` cannot write a message into the Maildir (a full disk, say), it logs an error and the
message stays in its state file's history, text and all, from where it can be read with
`bingle_cli chat`. It is written after the next message that `logclient` writes successfully.

**Spam limit.** `logclient --spam-limit <n>` forwards at most `n` messages a UTC day from each
sender; later ones that day are dropped, keeping only their message IDs, and the first is logged. The
counts survive a restart. See the
[developer guide](DEVELOPER.md#receiving-messages-for-a-mailer-logclient) for details. The limit is
per Bingle account, so one person with many registered accounts is not covered; registration cost
limits that.

## Setting up SES

Do this once per AWS account and region, in the AWS console under **Amazon SES** or with the AWS
command-line interface.

1. **Verify the sender address** (`SES_RELAY_FROM`). Either verify the single address, which sends a
   confirmation link to it, or verify the whole domain with DomainKeys Identified Mail (DKIM)
   records:

   ```bash
   aws sesv2 create-email-identity --email-identity relay@example.com --region ca-central-1
   ```

2. **Leave the sandbox, or verify the recipient too.** A new SES account is in the *sandbox*: it may
   send only to verified addresses, at most 200 a day. That is enough when the recipient is the
   operator's own mailbox: verify it with the same command. Otherwise request production access in
   the console (**Account dashboard → Request production access**).
3. **Credentials**, depending on `MAILER_SEND`:
   - `smtp`: create SMTP credentials (**SMTP settings → Create SMTP credentials**). This makes an
     Identity and Access Management (IAM) user allowed to send; keep the user name and password for
     `SES_SMTP_USER` and `SES_SMTP_PASS`. They are not the IAM user's access keys.
   - `ses-api`: give the role the mailer runs under permission for `ses:SendRawEmail` on the
     verified identity. No password is needed. The production deployment (#473) uses this.

## Deploying on AWS

In production the pipeline runs as two more containers in an express relay's Amazon Elastic
Container Service (ECS) Fargate task (issues #473 and #672), sharing the relay's task and public
IPv4 address. `aws/deploy_gateway.sh` builds the `gateway` image, deploys `aws/gateway_stack.yaml`,
then sets the relay stack's `Gateway*` parameters, which add the containers to the relay's task.
Between them they give:

- **two containers** in the relay's task, from the same image: `logclient` and the mailer (with
  `MAILER_SEND=ses-api`). They aren't essential to the task, so a gateway crash never stops the
  relay; ECS restarts a gateway container that exits. The relay service never runs two tasks at
  once, so two `logclient`s as one account never split its messages between them;
- **an encrypted Elastic File System (EFS) volume** at `/data` holding `state.json` and `maildir/`,
  so the account, its record of messages handed on, the spam counts and any unsent email survive
  redeploys and task replacement. Only the relay task's role can mount it, over TLS;
- **direct delivery**: inbound UDP is open, so senders reach `logclient` directly over DTLS. It
  reads its Sidewinder Mailbox on start and then every 15 minutes, a backstop for a message whose
  direct delivery failed and so went to the Mailbox, or that was sent while the gateway was down
  (`deploy_gateway.sh --poll-interval <secs>`; `0` reads it on start only);
- **permission on the relay task's role** to send through SES only as `--from`, granted by the
  gateway stack. There are no SMTP credentials;
- **a log group**, `/bingle/gateway/<stack>`, kept for 30 days, and the [alarms](#alarms).

The gateway stack owns the volume, the network rules, the permissions, the log group and the
alarms; the relay stack only runs the containers. Sharing the relay's task costs nothing extra: at
about 9% of the smallest Fargate task's CPU, the gateway fits beside the relay (about 8%). Running
it as its own service cost about $11.60 a month more, for a second task and a second public IPv4
address.

The price is coupling. Every relay deploy restarts the gateway, and every gateway deploy restarts
the relay, for a minute or two each time. A roll restarts the relay's task twice: once for the
relay's image and once for the gateway's.

The relay stack must stay while the gateway stack grants to its roles: delete the gateway stack
first (see [Removing it](#removing-it)).

### Before the first deploy

1. **SES**: verify the `--from` identity in the relay's region, as in [Setting up SES](#setting-up-ses).
   While the account is in the sandbox, the destination must be verified too; an address in a
   verified domain counts.
2. **Stop reading the account elsewhere.** Once the gateway runs, it takes every message sent to
   the account. A `bingle_cli chat` or app session signed in as the same account at the same time
   would take some messages that are then never emailed. Signing in briefly to reply is fine.
3. **Put the account's recovery phrase in Secrets Manager**, for the first start only. This reads
   it without echoing it or keeping it in shell history, and prints the secret's Amazon Resource
   Name (ARN):

   ```bash
   printf 'Recovery phrase: ' && read -rs P && echo && aws secretsmanager create-secret --name /bingle/gateway/first-start-phrase --secret-string "$P" --region <region> --query ARN --output text; unset P
   ```

### First deploy

```bash
aws/deploy_gateway.sh --relay-stack <relay stack> --to <inbox> --from <verified address> --handle <account handle> --passphrase-secret <secret ARN>
```

The relay stack must be an express relay (`deploy_relay.sh --express`). The gateway stack is named
`bingle-gateway-<relay stack>` unless `--stack-name` says otherwise. `--spam-limit` defaults to 20,
and the Algorand node file to the relay stack's. Then:

1. Follow the logs until `logclient: receiving as '<handle>'`:

   ```bash
   aws logs tail /bingle/gateway/bingle-gateway-<relay stack> --follow --region <region>
   ```

2. Send the account a message from the app, and check it arrives at the inbox.
3. The account is now in the state file on EFS. Deploy again without the phrase, so the task no
   longer reads it, then delete the secret. A full deploy keeps the current `--to`, `--from`,
   `--spam-limit`, `--poll-interval` and node file unless given new ones:

   ```bash
   aws/deploy_gateway.sh --relay-stack <relay stack>
   ```

   ```bash
   aws secretsmanager delete-secret --secret-id <secret ARN> --force-delete-without-recovery --region <region>
   ```

On that first start the task's entrypoint (`scripts/docker_gateway_start.sh`) hands the phrase to
`bingle_cli logclient` in a short-lived mode 0600 file on `/dev/shm`, which `logclient` deletes once
read, not on its command line, so a process listing doesn't show it (issue #628).

The state file on EFS holds the account's key, as a `bingle_cli` state file does. Anyone who can
mount the volume or change the task can act as the account.

### Redeploying

After a code change, redeploy with the new image; every other setting is kept:

```bash
aws/deploy_gateway.sh --relay-stack <relay stack> --redeploy-only
```

This changes only the relay stack's `GatewayImageUri`, and applies `aws/relay_express.yaml` as checked out, through a CloudFormation change set that is printed first. It runs without asking when it only replaces the task definition and updates the service, and asks y/N otherwise (`--yes` skips the question, `--dry-run` only shows it; #528). It restarts the relay as well. It doesn't change the gateway stack: a change to `aws/gateway_stack.yaml` needs a full deploy.

A MainNet release does this for you: list the gateway in the MainNet relay inventory as
`GATEWAY=<gateway stack> <relay stack> <region>`, and `scripts/roll_relays.sh` deploys it onto the
release with its relay (#489, `RELEASING.md`). The roll doesn't run this script: it passes
`aws/deploy_relay.sh --gateway-tag`, which changes `ImageUri` and `GatewayImageUri` in one change
set, so the relay restarts once, not twice (#718). Use `--redeploy-only` here for a gateway-only
change between releases.

To change `--to`, `--from`, `--spam-limit`, `--poll-interval` or `--alarm-email`, run a full deploy
(without the phrase), giving only what changes. The old task stops first, and `logclient` saves its
state file on the way out, so nothing is lost or sent twice.
While SES rejects sends (or is unreachable), messages wait in `/data/maildir/new/` and go out once
it accepts them again.

### Alarms

A gateway that stops emailing is otherwise silent: a quiet inbox looks the same as a day with no
reports. The stack can raise CloudWatch alarms for that (#487). They go to an address through
Amazon Simple Notification Service (SNS), whose email doesn't go through SES, so an alarm still
arrives when SES is what failed. Each alarm also emails when it clears.

Turn them on with a full deploy:

```bash
aws/deploy_gateway.sh --relay-stack <relay stack> --to <inbox> --from <verified address> --alarm-email <alarm address>
```

AWS then emails the alarm address a confirmation link from AWS Notifications. **Click it**, or no
alarm is delivered. A later full deploy keeps the alarm address unless given `--alarm-email` or
`--no-alarms`, and a redeploy or a roll keeps it too. Without an alarm address the stack has no
topic and no alarms.

| Alarm | Fires when | Log line it counts | First thing to run |
| --- | --- | --- | --- |
| `<stack>-no-heartbeat` | no heartbeat for 2 hours: the task is stopped or restarting, `logclient` has lost its relay, or logging is broken | `logclient: heartbeat: listening, N message(s) delivered`, every hour while `logclient` is listening | `aws logs tail /bingle/gateway/<stack> --since 3h --region <region>` |
| `<stack>-send-failing` | the mailer has failed to send for 30 minutes, for example SES paused, throttling or refusing the identity; the emails wait on the volume | `mailer: warning: could not send <file> (<reason>); will retry` | `aws logs filter-log-events --log-group-name /bingle/gateway/<stack> --filter-pattern '"mailer: warning"' --region <region> --query 'events[-5:].message'` |
| `<stack>-mailer-error` | SES rejected an email for good (it is in `/data/maildir/failed/` and won't be sent), or the mailer couldn't start | `mailer: error: SES rejected <file> (<reason>); moved to failed/`, or a start-up `mailer: error: ...` | `aws logs filter-log-events --log-group-name /bingle/gateway/<stack> --filter-pattern '"mailer: error"' --region <region> --query 'events[-5:].message'` |
| `<stack>-restarting` | `logclient` started more than 3 times in an hour: a restart loop. ECS restarts a gateway container that exits, at most once a minute, and nothing else reports it | `Bingle CLI starting. Version: ...` | `aws ecs describe-services --cluster <relay cluster> --services <relay service> --region <region> --query 'services[0].events[:5]'` |

The heartbeat alarm treats missing data as breaching, so it also fires while the relay service is
stopped. It clears within about an hour of `logclient` listening again: the first heartbeat comes
as soon as it listens.

An end-to-end canary, a test message sent from another account and checked in the inbox, would
also catch delivery problems after SES accepts the email (spam filtering, a full inbox). It is not
part of the stack.

### Moving a gateway into its relay's task (#672)

A gateway deployed before #672 runs as its own service in the gateway stack. One full deploy moves
it, keeping its settings, volume, log group and alarms:

```bash
aws/deploy_gateway.sh --relay-stack <relay stack> --region <region>
```

The gateway stack update removes the old service first (its `logclient` saves the state file as it
stops), then the relay task restarts with the gateway containers on the same volume. The gateway is
down for a few minutes, and the relay for a minute or two. Until then, `--redeploy-only`, and so a
roll, refuses that gateway and says to run this.

If the gateway stack update fails, CloudFormation rolls it back and the old service runs again. If
the relay step fails, its deployment circuit breaker rolls the relay back to its task without the
gateway, and the script prints the gateway's last log lines. The gateway stays down until a rerun
of the same command succeeds.

### Removing it

First take the containers out of the relay's task, by clearing the relay stack's gateway image:

```bash
aws cloudformation deploy --stack-name <relay stack> --template-file aws/relay_express.yaml --capabilities CAPABILITY_IAM --region <region> --parameter-overrides GatewayImageUri=
```

Then `aws cloudformation delete-stack --stack-name bingle-gateway-<relay stack> --region <region>`
deletes the permissions and the alarms but **keeps the EFS volume and the log group**, since the
volume holds the account and any unsent email. A new stack makes a new, empty volume and needs the
phrase again. Delete the old volume by hand once it is no longer needed.

## Testing against SES

To check the SES setup and the mailer without a Bingle client, put a hand-made email in a test
Maildir and make one pass. Use verified addresses for both ends while in the sandbox.

```bash
mkdir -p tmp/test_maildir/new
```

```bash
printf 'From: "mailer test (Bingle)" <relay@example.com>\r\nSubject: Bingle mailer test\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello from scripts/mailer.sh\r\n' > tmp/test_maildir/new/test.1
```

```bash
SES_REGION=ca-central-1 SES_RELAY_FROM=relay@example.com SES_SMTP_USER=<user> SES_SMTP_PASS=<password> scripts/mailer.sh --once helpdesk@example.com tmp/test_maildir
```

Expect `sent test.1 to helpdesk@example.com` on stderr, exit status 0, an empty
`tmp/test_maildir/new/`, and the email in the recipient's inbox. For `ses-api`, set
`MAILER_SEND=ses-api` with AWS credentials in place of the SMTP variables.
