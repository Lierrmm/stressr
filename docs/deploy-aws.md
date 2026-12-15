# Running the stressr server on AWS

> Status: the container is tested (build, health check, restart with data kept, SIGTERM stop, a real HTTPS run
> from inside it). The AWS steps below are a sketch of the usual setup and have **not** been run.

## Shape

```
you / CI ──HTTPS──> ALB (ACM certificate) ──HTTP :7070──> ECS Fargate task (stressr) ──> your targets
                                                              └─ EFS volume at /data (scenarios, runs, schedules)
```

- **One task, not several.** The server keeps its state in `/data`, so run exactly one copy. Two tasks sharing
  one volume would overwrite each other. Deploy with *minimum healthy 0%, maximum 100%* so the old task stops
  before the new one starts.
- **EFS for `/data`.** Without it a redeploy loses history. Create an EFS access point with POSIX user
  `10001:10001` (the user the image runs as) and mount it at `/data`.
- **HTTPS at the load balancer.** The server speaks plain HTTP. Terminate TLS on the ALB with an ACM
  certificate; the token then never crosses the network in clear.
- **Token in Secrets Manager.** Inject it as the `STRESSR_TOKEN` environment variable (task definition
  `secrets`). The server will not start on `0.0.0.0` without it.
- **Network.** Security group on the ALB: your office or VPN range only. Security group on the task: inbound
  7070 from the ALB only. For targets inside your VPC, put the task in the same VPC (private subnets); for
  public targets it needs a NAT gateway or a public IP.
- **Limit targets.** Pass `--allow-target host` (repeatable) in the task `command`, so nobody can aim it at
  production by accident.
- **Health check.** The image has one (`stressr healthcheck`). On the ALB target group use path `/api/health`.

## Image

```
docker build -t stressr .
aws ecr create-repository --repository-name stressr
docker tag stressr <account>.dkr.ecr.<region>.amazonaws.com/stressr:latest
aws ecr get-login-password | docker login --username AWS --password-stdin <account>.dkr.ecr.<region>.amazonaws.com
docker push <account>.dkr.ecr.<region>.amazonaws.com/stressr:latest
```

The same Dockerfile builds on ARM, so a Graviton task works too.

## Task definition (essentials)

```json
{
  "family": "stressr",
  "requiresCompatibilities": ["FARGATE"],
  "networkMode": "awsvpc",
  "cpu": "2048",
  "memory": "4096",
  "containerDefinitions": [{
    "name": "stressr",
    "image": "<account>.dkr.ecr.<region>.amazonaws.com/stressr:latest",
    "portMappings": [{ "containerPort": 7070 }],
    "command": ["--allow-target", "staging.example.com"],
    "secrets": [{ "name": "STRESSR_TOKEN", "valueFrom": "<secrets manager arn>" }],
    "mountPoints": [{ "sourceVolume": "data", "containerPath": "/data" }],
    "healthCheck": { "command": ["CMD", "stressr", "healthcheck", "--port", "7070"] },
    "stopTimeout": 30
  }],
  "volumes": [{
    "name": "data",
    "efsVolumeConfiguration": { "fileSystemId": "<fs-id>", "transitEncryption": "ENABLED",
      "authorizationConfig": { "accessPointId": "<fsap-id>" } }
  }]
}
```

## Things to know

- **Size the task for the load.** The generator is the part that needs CPU. 2 vCPU is a starting point, not a
  measured number: watch the *saturated starts* and p99 of a known-fast target, and raise it if the generator,
  not the target, is the bottleneck. Never test a target running on the same task.
- **A run in progress is lost** if the task stops (deploy, scale-in, failure). Finished runs are safe on EFS.
- **Cost:** outbound data to your targets is billed like any other egress.
- **Many generators:** for more load than one task gives, use `--shard` and `stressr merge` across several tasks
  (see the README), or run several servers, one per team.
