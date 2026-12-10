#!/bin/bash

set -e

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

# Configuration
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" &> /dev/null && pwd)"
PROJECT_ROOT="$(dirname "$SCRIPT_DIR")"
LOG_DIR="$PROJECT_ROOT/logs"

# Create logs directory
mkdir -p "$LOG_DIR"

# The user's own .env, moved aside (renamed, so its mode, contents and any
# symlink are untouched) while the local-mode .env is in place. ENV_BACKUP is
# set only once the move has succeeded; cleanup moves the file back on exit.
ENV_BACKUP_PATH="$PROJECT_ROOT/.env.e2e.bak"  # gitignored via *.bak
ENV_BACKUP=""

# Cleanup function
cleanup() {
    echo -e "${YELLOW}Cleaning up Docker containers...${NC}"
    cd "$PROJECT_ROOT"
    docker compose down || true
    if [ -n "$ENV_BACKUP" ] && { [ -e "$ENV_BACKUP" ] || [ -L "$ENV_BACKUP" ]; }; then
        mv -f "$ENV_BACKUP" "$PROJECT_ROOT/.env"
        ENV_BACKUP=""
        echo "Restored your original .env"
    fi
    echo -e "${GREEN}Cleanup completed${NC}"
}

# Set trap for cleanup. Interrupts exit (running cleanup once, via EXIT) rather
# than running cleanup and then carrying on with the script.
trap cleanup EXIT
trap 'exit 130' INT TERM

echo -e "${GREEN}Starting BLS Signature Aggregation Integration Test${NC}"
echo "Project root: $PROJECT_ROOT"
echo "Logs directory: $LOG_DIR"

# Step 1: Build verification script
echo -e "${YELLOW}Step 1: Building verification script...${NC}"
cd "$PROJECT_ROOT/scripts"
cargo build --release --bin verify_increments --quiet
cd "$PROJECT_ROOT"

# Step 2: Set up environment files
echo -e "${YELLOW}Step 2: Setting up environment files...${NC}"

# Copy config template
cp config/config.example.json config/config.json

# docker compose reads .env, so the local settings have to go there. The local
# .env is always built from example.env, so the run doesn't depend on personal
# settings; an existing .env is moved aside first and moved back by cleanup.
if [ -e "$ENV_BACKUP_PATH" ] || [ -L "$ENV_BACKUP_PATH" ]; then
    echo -e "${RED}.env.e2e.bak already exists, probably your .env from an interrupted run.${NC}"
    echo "Move it back to .env (or delete it) and run the script again."
    exit 1
fi

# Fork source: an exported FORK_URL, else an uncommented FORK_URL in the user's
# .env, else the public Sepolia RPC.
if [ -z "${FORK_URL:-}" ] && [ -f .env ]; then
    FORK_URL="$(sed -n "s/^FORK_URL=[\"']\{0,1\}\([^ #\"']*\).*/\1/p" .env | tail -n 1)"
fi
FORK_URL="${FORK_URL:-https://ethereum-sepolia-rpc.publicnode.com}"

if [ -e .env ] || [ -L .env ]; then
    mv .env "$ENV_BACKUP_PATH"
    ENV_BACKUP="$ENV_BACKUP_PATH"
    echo "Moved your .env to .env.e2e.bak; it will be restored when the script exits"
fi

# Write .env for local mode. sed reads example.env and writes a new .env through
# a redirect rather than editing in place, so there is no `sed -i` (whose syntax
# differs between GNU and BSD sed) and no stray backup file.
echo "Configuring .env for local mode..."

# Use default Anvil private key for testing
DEFAULT_PRIVATE_KEY="0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"

# Any FORK_URL line is dropped and the chosen URL appended with printf, so the
# URL never passes through sed (no escaping of & | \).
# The address range uncomments the Sepolia block of example.env only (the local
# chain is a Sepolia fork), leaving the Mainnet block commented out.
sed \
    -e 's|^HTTP_RPC=.*|HTTP_RPC=http://localhost:8545|' \
    -e 's|^WS_RPC=.*|WS_RPC=ws://localhost:8545|' \
    -e 's|^RPC_URL=.*|RPC_URL=http://ethereum:8545|' \
    -e 's|^ENVIRONMENT=.*|ENVIRONMENT=LOCAL|' \
    -e '/^#* *FORK_URL=/d' \
    -e "s|^PRIVATE_KEY=.*|PRIVATE_KEY=$DEFAULT_PRIVATE_KEY|" \
    -e "s|^FUNDED_KEY=.*|FUNDED_KEY=$DEFAULT_PRIVATE_KEY|" \
    -e '/EigenLayer Contract Addresses (Sepolia Testnet)/,/^$/s|^# *\([A-Z_]*_ADDRESS=\)|\1|' \
    example.env > .env
# End the last line before appending (sed keeps a missing final newline)
if [ -n "$(tail -c 1 .env)" ]; then
    echo >> .env
fi
printf 'FORK_URL=%s\n' "$FORK_URL" >> .env

echo "Environment configuration complete"

# Step 3: Pull Docker images
echo -e "${YELLOW}Step 3: Pulling Docker images...${NC}"
docker compose pull

# Step 4: Start Docker Compose services
echo -e "${YELLOW}Step 4: Starting Docker Compose services...${NC}"
docker compose up -d

# Show running containers
docker compose ps

# Step 5: Wait for EigenLayer setup to complete
echo -e "${YELLOW}Step 5: Waiting for EigenLayer setup to complete...${NC}"
timeout=300
elapsed=0

while [ $elapsed -lt $timeout ]; do
    # Check if eigenlayer container has completed setup
    if docker compose logs eigenlayer 2>/dev/null | grep -q "Operator 3 weight in quorum" && [ -f config/.nodes/avs_deploy.json ]; then
        echo -e "${GREEN}EigenLayer setup completed successfully${NC}"
        break
    fi
    
    echo "Waiting for EigenLayer setup... ($elapsed/$timeout seconds)"
    sleep 10
    elapsed=$((elapsed + 10))
done

if [ $elapsed -ge $timeout ]; then
    echo -e "${RED}Timeout waiting for EigenLayer setup${NC}"
    echo "Eigenlayer logs:"
    docker compose logs eigenlayer
    exit 1
fi

# Give extra time for nodes to initialize
echo "Waiting for nodes to initialize..."
sleep 30

# Step 6: Check service health
echo -e "${YELLOW}Step 6: Checking service health...${NC}"
for service in node-1 node-2 node-3 router; do
    if docker compose ps | grep -q "$service.*Up"; then
        echo "Service $service is running"
    else
        echo -e "${YELLOW}Warning: Service $service might not be ready${NC}"
    fi
done

# Step 7: Wait for aggregation cycles
echo -e "${YELLOW}Step 7: Waiting for signature aggregation cycles...${NC}"
echo "This will take approximately 2-3 minutes..."
sleep 120

# Step 8: Verify increments
echo -e "${YELLOW}Step 8: Verifying counter increments...${NC}"
cd scripts

# Source environment and run verification
source ../.env
export AVS_DEPLOYMENT_PATH="../config/.nodes/avs_deploy.json"

if [ ! -f "$AVS_DEPLOYMENT_PATH" ]; then
    echo -e "${RED}Deployment file not found at $AVS_DEPLOYMENT_PATH${NC}"
    exit 1
fi

echo "Running verification..."
cargo run -p commonware-avs-scripts --release --bin verify_increments

if [ $? -eq 0 ]; then
    echo -e "${GREEN}✅ Integration test PASSED! Counter was incremented successfully.${NC}"
    
    # Show some logs for confirmation
    echo -e "${YELLOW}Recent router logs:${NC}"
    docker compose logs --tail=20 router
    
    exit 0
else
    echo -e "${RED}❌ Integration test FAILED! Counter was not incremented as expected.${NC}"
    
    # Print logs for debugging
    echo -e "${YELLOW}Router logs:${NC}"
    docker compose logs router
    
    echo -e "${YELLOW}Node logs:${NC}"
    docker compose logs node-1 --tail=20
    docker compose logs node-2 --tail=20
    docker compose logs node-3 --tail=20
    
    echo -e "${YELLOW}EigenLayer logs:${NC}"
    docker compose logs eigenlayer --tail=50
    
    exit 1
fi