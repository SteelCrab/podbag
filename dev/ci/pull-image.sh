# shellcheck shell=bash
# Pull the same official image from another registry if the first one limits requests.
# Write just the selected reference to stdout so subsequent checks use that image.
pull_test_image() {
    local image=$1 candidate output
    shift
    local -a candidates=("$image")
    if [[ $image != */* ]]; then
        candidates=("docker.io/library/$image" "public.ecr.aws/docker/library/$image" "mirror.gcr.io/library/$image")
    fi
    for candidate in "${candidates[@]}"; do
        if output=$("$@" pull "$candidate" 2>&1); then
            printf '%s\n' "$candidate"
            return 0
        fi
        printf '%s\n' "$output" >&2
        case "$output" in
            *"HTTP 429"*|*"Too Many Requests"*|*TOOMANYREQUESTS*|*toomanyrequests*|*"rate limit"*) ;;
            *) return 1 ;;
        esac
    done
    return 1
}
