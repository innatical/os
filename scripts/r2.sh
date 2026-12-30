#!/bin/sh
# Copies one object to or from R2 over its S3 API, with bucket-scoped keys:
#   r2.sh get <bucket/key> <file>
#   r2.sh put <bucket/key> <file> [content type] [cache control]
#   r2.sh list <bucket/prefix>
#   r2.sh delete <bucket/folder/>
set -eu
: "${R2_ACCESS_KEY_ID:?is not set}" "${R2_SECRET_ACCESS_KEY:?is not set}" "${CLOUDFLARE_ACCOUNT_ID:?is not set}"
export AWS_ACCESS_KEY_ID="$R2_ACCESS_KEY_ID" AWS_SECRET_ACCESS_KEY="$R2_SECRET_ACCESS_KEY" AWS_DEFAULT_REGION=auto
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
endpoint="https://$CLOUDFLARE_ACCOUNT_ID.r2.cloudflarestorage.com"
case "${1:-}" in
    get) aws s3 cp --only-show-errors --endpoint-url "$endpoint" "s3://$2" "$3" ;;
    put)
        set -- "$2" "$3" "${4:-application/octet-stream}" "${5:-no-cache}"
        aws s3 cp --only-show-errors --endpoint-url "$endpoint" "$2" "s3://$1" --content-type "$3" --cache-control "$4"
        ;;
    list) aws s3api list-objects-v2 --endpoint-url "$endpoint" --bucket "${2%%/*}" --prefix "${2#*/}" --query 'Contents[].Key' --output text ;;
    delete)
        case "${2:-}" in ?*/?*/) ;; *) echo "$0: delete takes a folder ending in /" >&2; exit 2 ;; esac
        aws s3 rm --recursive --endpoint-url "$endpoint" "s3://$2"
        ;;
    *) echo "usage: r2.sh get <bucket/key> <file> | put <bucket/key> <file> [content type] [cache control] | list <bucket/prefix> | delete <bucket/folder/>" >&2; exit 2 ;;
esac
