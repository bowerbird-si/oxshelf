# Set up a support branch

Run these commands once per line as a repository administrator from a clean checkout with
the correct GitHub remote. The example uses a root tag. For an independent crate, include
its name and slash in the tag pattern. Check the support dates on `main` first.

Protect the exact branch before creating it. One ruleset restricts creation and updates to
repository administrators. The second keeps the same required check as the default main
ruleset, with no bypass. It exempts the initial branch creation so an old release commit
can be used. Keep any additional review or check requirements your repository uses.

```bash
set -euo pipefail
repo=$(gh repo view --json nameWithOwner --jq .nameWithOwner)
line=0.2
branch=release/$line
git fetch origin --tags
tag=$(git tag --list "v$line.*" --sort=-version:refname |
  grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sed -n '1p')
test -n "$tag"
sha=$(git rev-parse "refs/tags/$tag^{commit}")
test -z "$(git ls-remote --heads origin "refs/heads/$branch")"

gh api --method POST "repos/$repo/rulesets" --input - <<JSON
{
  "name": "$branch administrators", "target": "branch", "enforcement": "active",
  "conditions": {"ref_name": {"include": ["refs/heads/$branch"], "exclude": []}},
  "bypass_actors": [{"actor_type":"RepositoryRole","actor_id":5,"bypass_mode":"always"}],
  "rules": [{"type":"creation"},{"type":"update"}]
}
JSON
gh api --method POST "repos/$repo/rulesets" --input - <<JSON
{
  "name": "$branch package CI", "target": "branch", "enforcement": "active",
  "conditions": {"ref_name": {"include": ["refs/heads/$branch"], "exclude": []}},
  "bypass_actors": [],
  "rules": [
    {"type":"non_fast_forward"}, {"type":"deletion"},
    {"type":"required_status_checks","parameters":{
      "do_not_enforce_on_create":true, "strict_required_status_checks_policy":false,
      "required_status_checks":[{"context":"kit / kit ci","integration_id":15368}]
    }}
  ]
}
JSON
gh api --method POST "repos/$repo/git/refs" -f ref="refs/heads/$branch" -f sha="$sha"
```

Open the backport PR against this branch. Upgrade the pinned kit and review the generated
release workflow before allowing deployment. After the reviewed commit passes CI and is
fast-forwarded, run the following in the same shell from that commit. Keep the existing
`main` policy and add one exact branch policy. Leave the immutable tag ruleset in place.

```bash
gh api --method POST "repos/$repo/environments/release/deployment-branch-policies" \
  -f type=branch -f name="$branch"
scripts/kit release --setup
```

Stop if setup fails. When support ends, remove the exact deployment policy before
changing branch protection.

```bash
policy=$(gh api --paginate "repos/$repo/environments/release/deployment-branch-policies" |
  jq -er --arg branch "$branch" '.branch_policies[] | select(.type=="branch" and .name==$branch) | .id')
gh api --method DELETE "repos/$repo/environments/release/deployment-branch-policies/$policy"
```
